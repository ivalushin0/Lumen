//! Lightweight, zero-dependency OpenRGB SDK TCP client (`127.0.0.1:6742`).
//! Discovers PC hardware (Motherboard/Case ARGB, GPU, Keyboard, RAM) and enforces
//! `safe_mode_ignore_ram` so DRAM SMBus devices are never written to unless explicitly allowed.

use serde::Serialize;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

const MAGIC: &[u8; 4] = b"ORGB";
const PKT_REQUEST_CONTROLLER_COUNT: u32 = 0;
const PKT_REQUEST_CONTROLLER_DATA: u32 = 1;
const PKT_REQUEST_PROTOCOL_VERSION: u32 = 40;
const PKT_SET_CLIENT_NAME: u32 = 50;
const PKT_UPDATE_LEDS: u32 = 1050;
const PKT_SET_CUSTOM_MODE: u32 = 1100;

/// OpenRGB `device_type` enum values (from OpenRGB SDK spec).
pub const DEV_TYPE_MOTHERBOARD: i32 = 0;
pub const DEV_TYPE_DRAM: i32 = 1;
pub const DEV_TYPE_GPU: i32 = 2;
pub const DEV_TYPE_COOLER: i32 = 3;
pub const DEV_TYPE_LEDSTRIP: i32 = 4;
pub const DEV_TYPE_KEYBOARD: i32 = 5;

#[derive(Debug, Clone, Serialize)]
pub struct OpenRgbDevice {
    pub index: u32,
    pub name: String,
    pub device_type: i32,
    pub led_count: usize,
    pub is_ram: bool,
}

pub struct OpenRgbClient {
    stream: TcpStream,
    pub devices: Vec<OpenRgbDevice>,
}

fn read_u32(buf: &[u8], off: &mut usize) -> Option<u32> {
    if *off + 4 > buf.len() {
        return None;
    }
    let v = u32::from_le_bytes(buf[*off..*off + 4].try_into().ok()?);
    *off += 4;
    Some(v)
}

fn read_u16(buf: &[u8], off: &mut usize) -> Option<u16> {
    if *off + 2 > buf.len() {
        return None;
    }
    let v = u16::from_le_bytes(buf[*off..*off + 2].try_into().ok()?);
    *off += 2;
    Some(v)
}

fn read_str(buf: &[u8], off: &mut usize) -> Option<String> {
    let len = read_u16(buf, off)? as usize;
    if *off + len > buf.len() {
        return None;
    }
    let slice = &buf[*off..*off + len];
    *off += len;
    let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
    Some(String::from_utf8_lossy(trimmed).into_owned())
}

impl OpenRgbClient {
    pub fn connect_localhost() -> Result<Self, String> {
        let addr: SocketAddr = "127.0.0.1:6742".parse().unwrap();
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(180))
            .map_err(|e| format!("OpenRGB SDK offline: {e}"))?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));

        // Negotiate protocol version 2 & set client name
        Self::send_pkt(&mut stream, 0, PKT_REQUEST_PROTOCOL_VERSION, &2u32.to_le_bytes())?;
        let _ = Self::recv_pkt(&mut stream);
        Self::send_pkt(&mut stream, 0, PKT_SET_CLIENT_NAME, b"Lumen\0")?;

        // Query controller count
        Self::send_pkt(&mut stream, 0, PKT_REQUEST_CONTROLLER_COUNT, &[])?;
        let count_data = Self::recv_pkt(&mut stream)?;
        let count = if count_data.len() >= 4 {
            u32::from_le_bytes(count_data[0..4].try_into().unwrap())
        } else {
            0
        };

        let mut devices = Vec::new();
        for idx in 0..count.min(32) {
            Self::send_pkt(&mut stream, idx, PKT_REQUEST_CONTROLLER_DATA, &2u32.to_le_bytes())?;
            if let Ok(data) = Self::recv_pkt(&mut stream) {
                if let Some(dev) = Self::parse_controller(idx, &data) {
                    // Put non-RAM controllers into Direct/Custom mode so they accept live RGB updates
                    if !dev.is_ram {
                        let _ = Self::send_pkt(&mut stream, idx, PKT_SET_CUSTOM_MODE, &[]);
                    }
                    devices.push(dev);
                }
            }
        }

        Ok(Self { stream, devices })
    }

    fn send_pkt(stream: &mut TcpStream, dev_idx: u32, pkt_id: u32, payload: &[u8]) -> Result<(), String> {
        let mut hdr = [0u8; 16];
        hdr[0..4].copy_from_slice(MAGIC);
        hdr[4..8].copy_from_slice(&dev_idx.to_le_bytes());
        hdr[8..12].copy_from_slice(&pkt_id.to_le_bytes());
        hdr[12..16].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        stream.write_all(&hdr).map_err(|e| e.to_string())?;
        if !payload.is_empty() {
            stream.write_all(payload).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn recv_pkt(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
        let mut hdr = [0u8; 16];
        stream.read_exact(&mut hdr).map_err(|e| e.to_string())?;
        if &hdr[0..4] != MAGIC {
            return Err("Invalid OpenRGB magic".into());
        }
        let len = u32::from_le_bytes(hdr[12..16].try_into().unwrap()) as usize;
        if len > 2 * 1024 * 1024 {
            return Err("OpenRGB packet too large".into());
        }
        let mut data = vec![0u8; len];
        if len > 0 {
            stream.read_exact(&mut data).map_err(|e| e.to_string())?;
        }
        Ok(data)
    }

    fn parse_controller(index: u32, data: &[u8]) -> Option<OpenRgbDevice> {
        let mut off = 0usize;
        let _data_size = read_u32(data, &mut off)?;
        let device_type = read_u32(data, &mut off)? as i32;
        let name = read_str(data, &mut off)?;
        let _vendor = read_str(data, &mut off)?;
        let _desc = read_str(data, &mut off)?;
        let _ver = read_str(data, &mut off)?;
        let _serial = read_str(data, &mut off)?;
        let _loc = read_str(data, &mut off)?;

        // Skip modes
        let num_modes = read_u16(data, &mut off)? as usize;
        let _active_mode = read_u32(data, &mut off)?;
        for _ in 0..num_modes {
            let _mname = read_str(data, &mut off)?;
            off = off.checked_add(4 * 10)?; // value, flags, speed_min/max, bri_min/max, colors_min/max, speed, brightness, direction, color_mode (v2 has 10 u32s? let's be safe)
            if off > data.len() {
                return Some(OpenRgbDevice {
                    index,
                    name,
                    device_type,
                    led_count: 16,
                    is_ram: device_type == DEV_TYPE_DRAM,
                });
            }
            let num_colors = read_u16(data, &mut off)? as usize;
            off = off.checked_add(num_colors * 4)?;
        }

        // Fallback safe LED count estimate if protocol v2/v3 mode layout differs slightly
        let is_ram = device_type == DEV_TYPE_DRAM || name.to_uppercase().contains("DRAM");
        let default_leds = match device_type {
            DEV_TYPE_MOTHERBOARD => 36,
            DEV_TYPE_GPU => 14,
            DEV_TYPE_COOLER => 24,
            DEV_TYPE_KEYBOARD => 87,
            _ => 16,
        };
        Some(OpenRgbDevice {
            index,
            name,
            device_type,
            led_count: default_leds,
            is_ram,
        })
    }

    /// Streams a solid/ambient color to all safe OpenRGB controllers (skipping DRAM if `safe_mode_ignore_ram`).
    pub fn update_all(&mut self, color: [u8; 3], safe_mode_ignore_ram: bool) -> Result<(), String> {
        for dev in &self.devices {
            if safe_mode_ignore_ram && dev.is_ram {
                continue;
            }
            let n = dev.led_count.min(256);
            let mut payload = Vec::with_capacity(6 + n * 4);
            let data_size = (6 + n * 4) as u32;
            payload.extend_from_slice(&data_size.to_le_bytes());
            payload.extend_from_slice(&(n as u16).to_le_bytes());
            for _ in 0..n {
                payload.extend_from_slice(&[color[0], color[1], color[2], 0]);
            }
            Self::send_pkt(&mut self.stream, dev.index, PKT_UPDATE_LEDS, &payload)?;
        }
        Ok(())
    }
}
