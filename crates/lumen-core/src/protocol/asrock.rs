//! Exact native USB HID driver for ASRock Polychrome USB (VID 0x26CE, PID 0x01A2, Nuvoton NUC121ZC2),
//! ported directly from OpenRGB's `ASRockPolychromeUSBController.cpp`.

use hidapi::{HidApi, HidDevice};

pub const ASROCK_VID: u16 = 0x26CE;
pub const ASROCK_PID: u16 = 0x01A2;

const CMD_SET_ZONE: u8 = 0x10;
const CMD_COMMIT: u8 = 0x12;
const CMD_READ_HEADER: u8 = 0x14;
const CFG_LEDCOUNT: u8 = 0x02;
const CFG_RGSWAP: u8 = 0x03;

const MODE_OFF: u8 = 0x00;
const MODE_STATIC: u8 = 0x01;

#[derive(Debug, Clone)]
pub struct AsrockZone {
    pub zone_type: u8,
    pub num_leds: u8,
    pub rgswap: bool,
}

pub struct AsrockPolychrome {
    dev: HidDevice,
    pub zones: Vec<AsrockZone>,
    last_color: Option<[u8; 3]>,
    in_direct_mode: bool,
}

impl AsrockPolychrome {
    pub fn connect() -> Result<Self, String> {
        let api = HidApi::new().map_err(|e| format!("HidApi init: {e}"))?;
        let dev = api
            .open(ASROCK_VID, ASROCK_PID)
            .map_err(|e| format!("ASRock USB HID (26CE:01A2) not found: {e}"))?;

        let mut ctrl = Self {
            dev,
            zones: Vec::new(),
            last_color: None,
            in_direct_mode: false,
        };
        ctrl.read_config_tables();
        Ok(ctrl)
    }

    fn send_recv(&self, pkt: &[u8; 65]) -> Result<[u8; 64], String> {
        self.dev
            .write(pkt)
            .map_err(|e| format!("ASRock HID write failed: {e}"))?;
        let mut resp = [0u8; 64];
        let _ = self.dev.read_timeout(&mut resp, 150);
        Ok(resp)
    }

    fn read_config_tables(&mut self) {
        let mut pkt = [0u8; 65];
        pkt[0x01] = CMD_READ_HEADER;
        pkt[0x03] = CFG_LEDCOUNT;
        let led_resp = self.send_recv(&pkt).unwrap_or([0u8; 64]);

        pkt.fill(0);
        pkt[0x01] = CMD_READ_HEADER;
        pkt[0x03] = CFG_RGSWAP;
        let rg_resp = self.send_recv(&pkt).unwrap_or([0u8; 64]);
        let rgswap_mask = rg_resp[4];

        pkt.fill(0);
        pkt[0x01] = CMD_READ_HEADER;
        pkt[0x03] = 0x01;
        let avail_resp = self.send_recv(&pkt).unwrap_or([0u8; 64]);
        let avail_mask = avail_resp[4];

        self.zones.clear();
        for z in 0u8..8u8 {
            let count = led_resp[4 + z as usize];
            if count == 0x1E || ((avail_mask >> z) & 1) == 0 {
                continue;
            }
            self.zones.push(AsrockZone {
                zone_type: z,
                num_leds: count,
                rgswap: ((rgswap_mask >> z) & 1) != 0,
            });
        }
    }

    /// Writes Static RGB color (or OFF) to every active zone AND sets `allzone = 1` (`pkt[0x10] = 1`),
    /// calling `commit()` on ON/OFF state transitions so ASRock Z790 applies immediately without EEPROM wear.
    pub fn set_all_zones(&mut self, rgb: [u8; 3]) -> Result<(), String> {
        if let Some(prev) = self.last_color {
            let diff = (prev[0] as i16 - rgb[0] as i16).abs()
                + (prev[1] as i16 - rgb[1] as i16).abs()
                + (prev[2] as i16 - rgb[2] as i16).abs();
            if diff < 6 {
                return Ok(());
            }
        }

        let is_off = rgb == [0, 0, 0];
        let was_off = self.last_color.map(|c| c == [0, 0, 0]).unwrap_or(true);
        let mode = if is_off { MODE_OFF } else { MODE_STATIC };

        // 1. Write global allzone=1 packet (exact ASRRGBLED Polychrome Sync behavior)
        {
            let mut pkt = [0u8; 65];
            pkt[0x01] = CMD_SET_ZONE;
            pkt[0x03] = 0x00;
            pkt[0x04] = mode;
            pkt[0x05] = rgb[1]; // G
            pkt[0x06] = rgb[0]; // R
            pkt[0x07] = rgb[2]; // B
            pkt[0x08] = 0xE0;
            pkt[0x09] = 0xFF;
            pkt[0x10] = 0x01; // ALL_ZONES
            self.send_recv(&pkt)?;
        }

        // 2. Update all 8 zone slots (0..=7) so no header stays stuck in 0xE3
        for z_idx in 0u8..8u8 {
            let rgswap = self
                .zones
                .iter()
                .find(|z| z.zone_type == z_idx)
                .map(|z| z.rgswap)
                .unwrap_or(false);
            let mut pkt = [0u8; 65];
            pkt[0x01] = CMD_SET_ZONE;
            pkt[0x03] = z_idx;
            pkt[0x04] = mode;
            if rgswap {
                pkt[0x05] = rgb[0];
                pkt[0x06] = rgb[1];
            } else {
                pkt[0x05] = rgb[1];
                pkt[0x06] = rgb[0];
            }
            pkt[0x07] = rgb[2];
            pkt[0x08] = 0xE0;
            pkt[0x09] = 0xFF;
            pkt[0x10] = 0x00;
            let _ = self.send_recv(&pkt);
        }

        // Commit on initial write or ON<->OFF transition
        if self.last_color.is_none() || is_off != was_off {
            let _ = self.commit();
        }
        self.in_direct_mode = false;
        self.last_color = Some(rgb);
        Ok(())
    }

    pub fn get_zone_state(&self, zone_type: u8) -> Result<(u8, [u8; 3], u8), String> {
        let mut pkt = [0u8; 65];
        pkt[0x01] = 0x11; // READ_ZONE_CONFIG
        pkt[0x03] = zone_type;
        let resp = self.send_recv(&pkt)?;
        Ok((resp[0x04], [resp[0x05], resp[0x06], resp[0x07]], resp[0x08]))
    }

    pub fn dump_raw_tables(&self) {
        for hdr in 0u8..8u8 {
            let mut pkt = [0u8; 65];
            pkt[0x01] = CMD_READ_HEADER;
            pkt[0x03] = hdr;
            if let Ok(resp) = self.send_recv(&pkt) {
                println!("  HDR 0x{:02X}: {:02X?}", hdr, &resp[..16]);
            }
        }
        for z in 0u8..8u8 {
            let mut pkt = [0u8; 65];
            pkt[0x01] = 0x11;
            pkt[0x03] = z;
            if let Ok(resp) = self.send_recv(&pkt) {
                println!("  ZONE {}: {:02X?}", z, &resp[..18]);
            }
        }
    }

    pub fn commit(&self) -> Result<(), String> {
        let mut pkt = [0u8; 65];
        pkt[0x01] = CMD_COMMIT;
        let _ = self.send_recv(&pkt)?;
        Ok(())
    }
}
