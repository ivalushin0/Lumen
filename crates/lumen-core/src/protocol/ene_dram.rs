//! Native Windows driver for ENE DRAM (DDR4) RGB via PawnIO (`PawnIOLib.dll` + `SmbusI801.bin`).
//! Strictly probes ONLY ENE RGB addresses (`0x70..=0x77` — NEVER touches `0x50..=0x57` SPD EEPROM!)
//! and acquires the standard `Global\Access_SMBUS.HTP.Method` mutex around every transaction.

#[cfg(windows)]
mod win_impl {
    use std::path::PathBuf;
    use windows::core::PCSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
    use windows::Win32::System::Threading::{CreateMutexA, ReleaseMutex, WaitForSingleObject};

    const I2C_SMBUS_WRITE: u64 = 0;
    const I2C_SMBUS_READ: u64 = 1;
    const I2C_SMBUS_BYTE_DATA: u64 = 2;
    const I2C_SMBUS_WORD_DATA: u64 = 3;

    const ENE_REG_DEVICE_NAME: u16 = 0x1000;
    const ENE_REG_CONFIG_LED_COUNT: u16 = 0x1C02;
    const ENE_REG_COLORS_DIRECT_V1: u16 = 0x8000;
    const ENE_REG_COLORS_DIRECT_V2: u16 = 0x8100;
    const ENE_REG_DIRECT: u16 = 0x8020;
    const ENE_REG_APPLY: u16 = 0x80A0;

    type FnPawnOpen = unsafe extern "system" fn(*mut HANDLE) -> i32;
    type FnPawnLoad = unsafe extern "system" fn(HANDLE, *const u8, usize) -> i32;
    type FnPawnExec = unsafe extern "system" fn(
        HANDLE,
        *const i8,
        *const u64,
        usize,
        *mut u64,
        usize,
        *mut usize,
    ) -> i32;
    type FnPawnClose = unsafe extern "system" fn(HANDLE) -> i32;

    #[derive(Debug, Clone)]
    pub struct EneStick {
        pub addr: u8,
        pub version: String,
        pub led_count: u8,
        pub direct_reg: u16,
    }

    pub struct EneDramRgb {
        handle: HANDLE,
        mutex: HANDLE,
        exec_fn: FnPawnExec,
        close_fn: FnPawnClose,
        pub sticks: Vec<EneStick>,
        last_color: Option<[u8; 3]>,
    }

    unsafe impl Send for EneDramRgb {}

    fn find_smbus_i801_bin() -> Option<PathBuf> {
        let mut candidates = vec![
            PathBuf::from(r"C:\Program Files\PawnIO\SmbusI801.bin"),
            PathBuf::from(r"E:\games\steam\steamapps\common\Skydimo\SmbusI801.bin"),
            PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\Skydimo\SmbusI801.bin"),
            PathBuf::from(r"D:\SteamLibrary\steamapps\common\Skydimo\SmbusI801.bin"),
            PathBuf::from(r"D:\Dev\Lumen\SmbusI801.bin"),
        ];
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.insert(0, dir.join("SmbusI801.bin"));
            }
        }
        candidates.into_iter().find(|p| p.exists())
    }

    impl EneDramRgb {
        pub fn connect() -> Result<Self, String> {
            unsafe {
                let lib = LoadLibraryA(PCSTR(b"C:\\Program Files\\PawnIO\\PawnIOLib.dll\0".as_ptr()))
                    .map_err(|e| format!("PawnIOLib.dll load failed: {e}"))?;

                let open_fn: FnPawnOpen = std::mem::transmute(
                    GetProcAddress(lib, PCSTR(b"pawnio_open\0".as_ptr()))
                        .ok_or("pawnio_open not found")?,
                );
                let load_fn: FnPawnLoad = std::mem::transmute(
                    GetProcAddress(lib, PCSTR(b"pawnio_load\0".as_ptr()))
                        .ok_or("pawnio_load not found")?,
                );
                let exec_fn: FnPawnExec = std::mem::transmute(
                    GetProcAddress(lib, PCSTR(b"pawnio_execute\0".as_ptr()))
                        .ok_or("pawnio_execute not found")?,
                );
                let close_fn: FnPawnClose = std::mem::transmute(
                    GetProcAddress(lib, PCSTR(b"pawnio_close\0".as_ptr()))
                        .ok_or("pawnio_close not found")?,
                );

                let bin_path = find_smbus_i801_bin()
                    .ok_or("SmbusI801.bin not found (PawnIO SMBus module)")?;
                let blob = std::fs::read(&bin_path)
                    .map_err(|e| format!("Failed reading {}: {e}", bin_path.display()))?;

                let mut handle = HANDLE(std::ptr::null_mut());
                let hr = open_fn(&mut handle);
                if hr < 0 {
                    return Err(format!("pawnio_open failed: 0x{:08X}", hr as u32));
                }
                let hr = load_fn(handle, blob.as_ptr(), blob.len());
                if hr < 0 {
                    close_fn(handle);
                    return Err(format!("pawnio_load SmbusI801 failed: 0x{:08X}", hr as u32));
                }

                let mutex = CreateMutexA(
                    None,
                    false,
                    PCSTR(b"Global\\Access_SMBUS.HTP.Method\0".as_ptr()),
                )
                .unwrap_or(HANDLE(std::ptr::null_mut()));

                let mut ctrl = Self {
                    handle,
                    mutex,
                    exec_fn,
                    close_fn,
                    sticks: Vec::new(),
                    last_color: None,
                };

                // Strictly scan ONLY ENE DRAM RGB addresses 0x70..=0x77 (never 0x50..=0x57 SPD!)
                for addr in 0x70u8..=0x77u8 {
                    if let Some(stick) = ctrl.probe_stick(addr) {
                        // Switch stick to Direct mode so we can stream live colors smoothly
                        let _ = ctrl.ene_write_byte(stick.addr, ENE_REG_DIRECT, 0x01);
                        let _ = ctrl.ene_write_byte(stick.addr, ENE_REG_APPLY, 0x01);
                        ctrl.sticks.push(stick);
                    }
                }

                if ctrl.sticks.is_empty() {
                    return Err("No ENE DRAM sticks detected on SMBus 0x70..=0x77".into());
                }
                Ok(ctrl)
            }
        }

        fn lock_smbus(&self) {
            unsafe {
                if !self.mutex.is_invalid() && !self.mutex.0.is_null() {
                    let _ = WaitForSingleObject(self.mutex, 250);
                }
            }
        }

        fn unlock_smbus(&self) {
            unsafe {
                if !self.mutex.is_invalid() && !self.mutex.0.is_null() {
                    let _ = ReleaseMutex(self.mutex);
                }
            }
        }

        fn smbus_write_word(&self, addr: u8, cmd: u8, val: u16) -> Result<(), i32> {
            unsafe {
                let input = [
                    addr as u64,
                    I2C_SMBUS_WRITE,
                    cmd as u64,
                    I2C_SMBUS_WORD_DATA,
                    val as u64,
                ];
                let mut out = [0u64; 1];
                let mut ret_sz = 0usize;
                let hr = (self.exec_fn)(
                    self.handle,
                    b"ioctl_smbus_xfer\0".as_ptr() as *const i8,
                    input.as_ptr(),
                    input.len(),
                    out.as_mut_ptr(),
                    0,
                    &mut ret_sz,
                );
                if hr < 0 { Err(hr) } else { Ok(()) }
            }
        }

        fn smbus_write_byte(&self, addr: u8, cmd: u8, val: u8) -> Result<(), i32> {
            unsafe {
                let input = [
                    addr as u64,
                    I2C_SMBUS_WRITE,
                    cmd as u64,
                    I2C_SMBUS_BYTE_DATA,
                    val as u64,
                ];
                let mut out = [0u64; 1];
                let mut ret_sz = 0usize;
                let hr = (self.exec_fn)(
                    self.handle,
                    b"ioctl_smbus_xfer\0".as_ptr() as *const i8,
                    input.as_ptr(),
                    input.len(),
                    out.as_mut_ptr(),
                    0,
                    &mut ret_sz,
                );
                if hr < 0 { Err(hr) } else { Ok(()) }
            }
        }

        fn smbus_read_byte(&self, addr: u8, cmd: u8) -> Result<u8, i32> {
            unsafe {
                let input = [
                    addr as u64,
                    I2C_SMBUS_READ,
                    cmd as u64,
                    I2C_SMBUS_BYTE_DATA,
                ];
                let mut out = [0u64; 1];
                let mut ret_sz = 0usize;
                let hr = (self.exec_fn)(
                    self.handle,
                    b"ioctl_smbus_xfer\0".as_ptr() as *const i8,
                    input.as_ptr(),
                    input.len(),
                    out.as_mut_ptr(),
                    1,
                    &mut ret_sz,
                );
                if hr < 0 { Err(hr) } else { Ok((out[0] & 0xFF) as u8) }
            }
        }

        fn ene_read_byte(&self, addr: u8, reg: u16) -> Result<u8, i32> {
            let swapped = reg.swap_bytes();
            self.smbus_write_word(addr, 0x00, swapped)?;
            self.smbus_read_byte(addr, 0x81)
        }

        fn ene_write_byte(&self, addr: u8, reg: u16, val: u8) -> Result<(), i32> {
            let swapped = reg.swap_bytes();
            self.smbus_write_word(addr, 0x00, swapped)?;
            self.smbus_write_byte(addr, 0x01, val)
        }

        fn probe_stick(&self, addr: u8) -> Option<EneStick> {
            self.lock_smbus();
            let mut name_bytes = [0u8; 16];
            for (i, slot) in name_bytes.iter_mut().enumerate() {
                match self.ene_read_byte(addr, ENE_REG_DEVICE_NAME + i as u16) {
                    Ok(b) => *slot = b,
                    Err(_) => {
                        self.unlock_smbus();
                        return None;
                    }
                }
            }
            let version = String::from_utf8_lossy(&name_bytes)
                .trim_end_matches('\0')
                .to_string();
            let direct_reg = if version == "AUDA0-E6K5-0101" {
                ENE_REG_COLORS_DIRECT_V2
            } else if version == "DIMM_LED-0102" || version == "DIMM_LED-0103" {
                ENE_REG_COLORS_DIRECT_V1
            } else {
                self.unlock_smbus();
                return None;
            };
            let led_count = self
                .ene_read_byte(addr, ENE_REG_CONFIG_LED_COUNT)
                .unwrap_or(5)
                .clamp(1, 12);
            self.unlock_smbus();
            Some(EneStick {
                addr,
                version,
                led_count,
                direct_reg,
            })
        }

        pub fn probe_smbus_addr(addr: u8) -> Option<[u8; 4]> {
            unsafe {
                let lib = LoadLibraryA(PCSTR(b"C:\\Program Files\\PawnIO\\PawnIOLib.dll\0".as_ptr())).ok()?;
                let open_fn: FnPawnOpen = std::mem::transmute(GetProcAddress(lib, PCSTR(b"pawnio_open\0".as_ptr()))?);
                let load_fn: FnPawnLoad = std::mem::transmute(GetProcAddress(lib, PCSTR(b"pawnio_load\0".as_ptr()))?);
                let exec_fn: FnPawnExec = std::mem::transmute(GetProcAddress(lib, PCSTR(b"pawnio_execute\0".as_ptr()))?);
                let close_fn: FnPawnClose = std::mem::transmute(GetProcAddress(lib, PCSTR(b"pawnio_close\0".as_ptr()))?);
                let bin_path = find_smbus_i801_bin()?;
                let blob = std::fs::read(&bin_path).ok()?;
                let mut handle = HANDLE(std::ptr::null_mut());
                if open_fn(&mut handle) < 0 { return None; }
                if load_fn(handle, blob.as_ptr(), blob.len()) < 0 { close_fn(handle); return None; }
                let mut res = [0u8; 4];
                let mut any_ok = false;
                for cmd in 0u64..4u64 {
                    let input = [addr as u64, I2C_SMBUS_READ, cmd, I2C_SMBUS_BYTE_DATA];
                    let mut out = [0u64; 1];
                    let mut ret_sz = 0usize;
                    if exec_fn(handle, b"ioctl_smbus_xfer\0".as_ptr() as *const i8, input.as_ptr(), input.len(), out.as_mut_ptr(), 1, &mut ret_sz) >= 0 {
                        res[cmd as usize] = (out[0] & 0xFF) as u8;
                        any_ok = true;
                    }
                }
                close_fn(handle);
                if any_ok { Some(res) } else { None }
            }
        }

        pub fn set_color(&mut self, rgb: [u8; 3]) -> Result<(), String> {
            if let Some(prev) = self.last_color {
                let diff = (prev[0] as i16 - rgb[0] as i16).abs()
                    + (prev[1] as i16 - rgb[1] as i16).abs()
                    + (prev[2] as i16 - rgb[2] as i16).abs();
                if diff < 6 {
                    return Ok(());
                }
            }

            self.lock_smbus();
            // ENE DRAM color byte order is R, B, G!
            for stick in &self.sticks {
                for led in 0..stick.led_count as u16 {
                    let base = stick.direct_reg + led * 3;
                    let _ = self.ene_write_byte(stick.addr, base, rgb[0]);
                    let _ = self.ene_write_byte(stick.addr, base + 1, rgb[2]);
                    let _ = self.ene_write_byte(stick.addr, base + 2, rgb[1]);
                }
            }
            self.unlock_smbus();
            self.last_color = Some(rgb);
            Ok(())
        }
    }

    impl Drop for EneDramRgb {
        fn drop(&mut self) {
            unsafe {
                let _ = (self.close_fn)(self.handle);
                if !self.mutex.is_invalid() && !self.mutex.0.is_null() {
                    let _ = CloseHandle(self.mutex);
                }
            }
        }
    }
}

#[cfg(windows)]
pub use win_impl::EneDramRgb;

#[cfg(not(windows))]
pub struct EneDramRgb;
#[cfg(not(windows))]
impl EneDramRgb {
    pub fn connect() -> Result<Self, String> {
        Err("Windows only".into())
    }
    pub fn set_color(&mut self, _rgb: [u8; 3]) -> Result<(), String> {
        Ok(())
    }
}
