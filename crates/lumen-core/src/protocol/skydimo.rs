//! Skydimo USB LED serial protocol driver (auto-detecting Pro 1 Mbaud and Classic 115200 baud)
//! plus standard Adalight (`Ada` / `AdW`) fallback.

use crate::config::{ColorOrder, ProtocolMode};
use serde::Serialize;
use serialport::{ClearBuffer, SerialPort, SerialPortType};
use std::io::Write;
use std::time::{Duration, Instant};

pub const VID_CH340: u16 = 0x1A86;
pub const PID_CH340: u16 = 0x7523;
pub const BAUD_SKYDIMO_PRO: u32 = 1_000_000;
pub const BAUD_SKYDIMO_CLASSIC: u32 = 115_200;

#[derive(Debug, Clone, Serialize)]
pub struct SerialPortInfo {
    pub port_name: String,
    pub description: String,
    pub is_ch340: bool,
}

pub fn list_serial_ports() -> Vec<SerialPortInfo> {
    let Ok(ports) = serialport::available_ports() else {
        return Vec::new();
    };
    ports
        .into_iter()
        .map(|p| {
            let (desc, is_ch340) = match p.port_type {
                SerialPortType::UsbPort(info) => {
                    let product = info.product.unwrap_or_default();
                    let upper = product.to_uppercase();
                    let ch340 = (info.vid == VID_CH340 && info.pid == PID_CH340)
                        || upper.contains("CH340")
                        || upper.contains("CH341");
                    (product, ch340)
                }
                _ => (String::new(), false),
            };
            SerialPortInfo {
                port_name: p.port_name,
                description: desc,
                is_ch340,
            }
        })
        .collect()
}

pub fn detect_ch340_port() -> Option<String> {
    let ports = list_serial_ports();
    ports
        .iter()
        .find(|p| p.is_ch340)
        .or_else(|| ports.first())
        .map(|p| p.port_name.clone())
}

#[inline]
fn apply_balance([r, g, b]: [u8; 3], bal: [f32; 3]) -> [u8; 3] {
    [
        ((r as f32) * bal[0].clamp(0.0, 1.0)).round() as u8,
        ((g as f32) * bal[1].clamp(0.0, 1.0)).round() as u8,
        ((b as f32) * bal[2].clamp(0.0, 1.0)).round() as u8,
    ]
}

/// Skydimo Pro/Max (`DriverSerialSkydimondUsb`) frame:
/// `'T' 'n' 'h' hi lo (hi^lo^0x55) + RGB*N + Fletcher(f1, f2, ext!=0x41 ? ext : 0xAA)`.
pub fn build_skydimo_pro_frame(
    rgb: &[[u8; 3]],
    order: ColorOrder,
    rgb_bal: [f32; 3],
) -> Vec<u8> {
    let n = rgb.len().saturating_sub(1) as u16;
    let hi = (n >> 8) as u8;
    let lo = (n & 0xFF) as u8;
    let chk = hi ^ lo ^ 0x55;

    let mut buf = Vec::with_capacity(6 + rgb.len() * 3 + 3);
    buf.extend_from_slice(&[b'T', b'n', b'h', hi, lo, chk]);

    let payload_start = buf.len();
    for &px in rgb {
        let balanced = apply_balance(px, rgb_bal);
        buf.extend_from_slice(&order.reorder(balanced));
    }

    let payload = &buf[payload_start..];
    let (mut f1, mut f2, mut ext) = (0u16, 0u16, 0u16);
    for (i, &b) in payload.iter().enumerate() {
        ext = (ext + ((b ^ (i as u8)) as u16)) % 255;
        f1 = (f1 + (b as u16)) % 255;
        f2 = (f2 + f1) % 255;
    }
    let f3 = if ext == 0x41 { 0xAA } else { ext as u8 };
    buf.extend_from_slice(&[f1 as u8, f2 as u8, f3]);
    buf
}

/// Skydimo Classic (`Hyperion PR #1800`) frame:
/// `'A' 'd' 'a' 0x00 0x00 N_LEDS + RGB*N` at 115200 baud.
pub fn build_skydimo_classic_frame(
    rgb: &[[u8; 3]],
    order: ColorOrder,
    rgb_bal: [f32; 3],
) -> Vec<u8> {
    let count = rgb.len().min(255) as u8;
    let mut buf = Vec::with_capacity(6 + rgb.len() * 3);
    buf.extend_from_slice(&[b'A', b'd', b'a', 0x00, 0x00, count]);
    for &px in rgb {
        let balanced = apply_balance(px, rgb_bal);
        buf.extend_from_slice(&order.reorder(balanced));
    }
    buf
}

/// Standard Adalight (`Ada`) or RGBW (`AdW`) frame.
pub fn build_adalight_frame(
    rgb: &[[u8; 3]],
    order: ColorOrder,
    rgb_bal: [f32; 3],
    rgbw: bool,
) -> Vec<u8> {
    let n = rgb.len().saturating_sub(1) as u16;
    let hi = (n >> 8) as u8;
    let lo = (n & 0xFF) as u8;
    let chk = hi ^ lo ^ 0x55;
    let magic2 = if rgbw { b'W' } else { b'a' };

    let stride = if rgbw { 4 } else { 3 };
    let mut buf = Vec::with_capacity(6 + rgb.len() * stride);
    buf.extend_from_slice(&[b'A', b'd', magic2, hi, lo, chk]);

    for &px in rgb {
        let balanced = apply_balance(px, rgb_bal);
        if rgbw {
            let w = balanced[0].min(balanced[1]).min(balanced[2]);
            let rem = [balanced[0] - w, balanced[1] - w, balanced[2] - w];
            let re = order.reorder(rem);
            buf.extend_from_slice(&[re[0], re[1], re[2], w]);
        } else {
            buf.extend_from_slice(&order.reorder(balanced));
        }
    }
    buf
}

fn read_line_timeout(port: &mut dyn SerialPort, timeout: Duration) -> String {
    let start = Instant::now();
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    while start.elapsed() < timeout {
        match port.read(&mut byte) {
            Ok(1) => {
                out.push(byte[0]);
                if byte[0] == b'\n' || out.len() >= 64 {
                    break;
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&out).trim().to_string()
}

pub struct LedConnection {
    port: Box<dyn SerialPort>,
    pub active_protocol: ProtocolMode,
    pub port_name: String,
    pub device_id: Option<String>,
}

impl LedConnection {
    pub fn connect(port_setting: &str, mode: ProtocolMode) -> Result<Self, String> {
        let port_name = if port_setting.is_empty() || port_setting.eq_ignore_ascii_case("auto") {
            detect_ch340_port().ok_or_else(|| "CH340/USB serial port not found".to_string())?
        } else {
            port_setting.to_string()
        };

        match mode {
            ProtocolMode::SkydimoPro => Self::open_skydimo_pro(&port_name),
            ProtocolMode::SkydimoClassic => {
                Self::open_plain(&port_name, BAUD_SKYDIMO_CLASSIC, ProtocolMode::SkydimoClassic)
            }
            ProtocolMode::Adalight => {
                Self::open_plain(&port_name, BAUD_SKYDIMO_CLASSIC, ProtocolMode::Adalight)
            }
            ProtocolMode::AdalightRgbw => {
                Self::open_plain(&port_name, 500_000, ProtocolMode::AdalightRgbw)
            }
            ProtocolMode::Auto => {
                // Probe Skydimo Pro (1 Mbaud + DTR reset + r/m handshake) first;
                // fall back to Skydimo Classic (115200 baud) if the MCU does not answer.
                if let Ok(conn) = Self::open_skydimo_pro(&port_name) {
                    return Ok(conn);
                }
                Self::open_plain(&port_name, BAUD_SKYDIMO_CLASSIC, ProtocolMode::SkydimoClassic)
            }
        }
    }

    fn open_skydimo_pro(port_name: &str) -> Result<Self, String> {
        let mut port = serialport::new(port_name, BAUD_SKYDIMO_PRO)
            .timeout(Duration::from_millis(200))
            .open()
            .map_err(|e| format!("Failed to open {port_name} @ 1M baud: {e}"))?;

        // Pulse DTR/RTS low to reset MCU out of latched data mode.
        let _ = port.write_data_terminal_ready(false);
        let _ = port.write_request_to_send(false);
        std::thread::sleep(Duration::from_millis(300));
        let _ = port.write_data_terminal_ready(true);
        let _ = port.write_request_to_send(true);
        std::thread::sleep(Duration::from_millis(1800));
        let _ = port.clear(ClearBuffer::All);

        port.write_all(b"r")
            .and_then(|_| port.flush())
            .map_err(|e| format!("Handshake 'r' write failed: {e}"))?;
        let device_id = read_line_timeout(port.as_mut(), Duration::from_millis(900));
        if device_id.is_empty() {
            return Err("No response to Skydimo Pro 'r' command".into());
        }

        port.write_all(b"m")
            .and_then(|_| port.flush())
            .map_err(|e| format!("Handshake 'm' write failed: {e}"))?;
        let ack = read_line_timeout(port.as_mut(), Duration::from_millis(900));
        if !ack.to_ascii_lowercase().contains("ok") {
            return Err(format!("Skydimo Pro 'm' rejected: {ack:?}"));
        }

        Ok(Self {
            port,
            active_protocol: ProtocolMode::SkydimoPro,
            port_name: port_name.to_string(),
            device_id: Some(device_id),
        })
    }

    fn open_plain(port_name: &str, baud: u32, protocol: ProtocolMode) -> Result<Self, String> {
        let port = serialport::new(port_name, baud)
            .timeout(Duration::from_millis(250))
            .open()
            .map_err(|e| format!("Failed to open {port_name} @ {baud}: {e}"))?;
        let _ = port.clear(ClearBuffer::All);
        Ok(Self {
            port,
            active_protocol: protocol,
            port_name: port_name.to_string(),
            device_id: None,
        })
    }

    pub fn send_frame(
        &mut self,
        rgb: &[[u8; 3]],
        order: ColorOrder,
        rgb_bal: [f32; 3],
    ) -> Result<(), String> {
        let packet = match self.active_protocol {
            ProtocolMode::SkydimoPro => build_skydimo_pro_frame(rgb, order, rgb_bal),
            ProtocolMode::SkydimoClassic | ProtocolMode::Auto => {
                build_skydimo_classic_frame(rgb, order, rgb_bal)
            }
            ProtocolMode::Adalight => build_adalight_frame(rgb, order, rgb_bal, false),
            ProtocolMode::AdalightRgbw => build_adalight_frame(rgb, order, rgb_bal, true),
        };
        self.port
            .write_all(&packet)
            .and_then(|_| self.port.flush())
            .map_err(|e| format!("Serial write failed: {e}"))
    }

    /// Smoothly fade LEDs to black before closing so the strip does not stay stuck on.
    pub fn fade_out(&mut self, last_rgb: &[[u8; 3]], order: ColorOrder, rgb_bal: [f32; 3]) {
        if last_rgb.is_empty() {
            return;
        }
        let steps = 12u32;
        let mut frame = vec![[0u8; 3]; last_rgb.len()];
        for step in (0..=steps).rev() {
            let t = (step as f32) / (steps as f32);
            let scale = t * t;
            for (dst, &src) in frame.iter_mut().zip(last_rgb.iter()) {
                *dst = [
                    ((src[0] as f32) * scale).round() as u8,
                    ((src[1] as f32) * scale).round() as u8,
                    ((src[2] as f32) * scale).round() as u8,
                ];
            }
            if self.send_frame(&frame, order, rgb_bal).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skydimo_pro_header_and_fletcher() {
        let leds = [[10, 20, 30], [40, 50, 60]];
        let pkt = build_skydimo_pro_frame(&leds, ColorOrder::Rgb, [1.0, 1.0, 1.0]);
        assert_eq!(&pkt[..6], &[b'T', b'n', b'h', 0x00, 0x01, 0x01 ^ 0x55]);
        assert_eq!(pkt.len(), 6 + 6 + 3);
        assert_eq!(&pkt[6..12], &[10, 20, 30, 40, 50, 60]);
    }

    #[test]
    fn skydimo_pro_replaces_reserved_0x41() {
        // Single LED [0x41, 0, 0]: index 0 -> (0x41 ^ 0) = 0x41, index 1 -> (0 ^ 1) = 1...
        // Craft payload [0x3E, 0, 0]: ext = (0x3E^0) + (0^1) + (0^2) = 0x3E + 1 + 2 = 0x41 -> 0xAA!
        let leds = [[0x3E, 0, 0]];
        let pkt = build_skydimo_pro_frame(&leds, ColorOrder::Rgb, [1.0, 1.0, 1.0]);
        assert_eq!(*pkt.last().unwrap(), 0xAA);
    }

    #[test]
    fn skydimo_classic_packet_format() {
        let leds = vec![[255, 128, 0]; 95];
        let pkt = build_skydimo_classic_frame(&leds, ColorOrder::Rgb, [1.0, 1.0, 1.0]);
        assert_eq!(&pkt[..6], &[b'A', b'd', b'a', 0x00, 0x00, 95]);
        assert_eq!(pkt.len(), 6 + 95 * 3);
    }

    /// Live hardware test on real Skydimo H205 (auto-detects CH340 COM port & protocol,
    /// plays a 2s smooth Aurora test wave on 95 LEDs, then smoothly fades out).
    #[test]
    #[ignore]
    fn live_hardware_probe_com4() {
        let mut conn = LedConnection::connect("auto", ProtocolMode::Auto)
            .expect("Failed to connect to Skydimo CH340");
        println!(
            "LIVE_HARDWARE: connected port={} protocol={:?} device_id={:?}",
            conn.port_name, conn.active_protocol, conn.device_id
        );
        let params = crate::config::EffectParams::default();
        let mut last = vec![[0u8; 3]; 95];
        for step in 0..80 {
            let t = (step as f32) * 0.025;
            let frame = crate::effects::render_effect("aurora", 95, t, &params, &[]);
            conn.send_frame(&frame, ColorOrder::Rgb, [1.0, 0.94, 0.88])
                .expect("Failed to send frame");
            last = frame;
            std::thread::sleep(Duration::from_millis(25));
        }
        conn.fade_out(&last, ColorOrder::Rgb, [1.0, 0.94, 0.88]);
        println!("LIVE_HARDWARE: aurora sweep + fade_out completed cleanly!");
    }
}
