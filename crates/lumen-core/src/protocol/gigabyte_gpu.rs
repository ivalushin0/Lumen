//! Native Windows driver for Gigabyte RGB Fusion 2 GPUs (e.g. RTX 4080 GAMING OC)
//! communicating over NVIDIA NvAPI I2C (`nvapi64.dll` -> `NvAPI_I2CWriteEx` / `NvAPI_I2CReadEx` @ `0x71`).
//! Auto-probes I2C ports using OpenRGB's `0xAB` handshake so it locks onto the exact RGB bus!

#[cfg(windows)]
mod win_impl {
    use std::ffi::c_void;
    use windows::core::PCSTR;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};

    const NVAPI_ID_INITIALIZE: u32 = 0x0150_E828;
    const NVAPI_ID_ENUM_PHYSICAL_GPUS: u32 = 0xE5AC_921F;
    const NVAPI_ID_I2C_WRITE_EX: u32 = 0x283A_C65A;
    const NVAPI_ID_I2C_READ_EX: u32 = 0x4D7B_0709;

    const GIGABYTE_I2C_ADDR: u8 = 0x71;
    const REG_MODE: u8 = 0x88;
    const REG_COLOR_LEFT_MID: u8 = 0xB0;
    const REG_COLOR_RIGHT: u8 = 0xB1;
    const MODE_STATIC: u8 = 0x01;

    type FnQueryInterface = unsafe extern "C" fn(u32) -> *const c_void;
    type FnInitialize = unsafe extern "C" fn() -> i32;
    type FnEnumPhysicalGpus = unsafe extern "C" fn(*mut *mut c_void, *mut u32) -> i32;
    type FnI2cOpEx = unsafe extern "C" fn(*mut c_void, *mut NvI2cInfoV3, *mut u32) -> i32;

    #[repr(C)]
    struct NvI2cInfoV3 {
        version: u32,
        display_mask: u32,
        is_ddc_port: u8,
        i2c_dev_address: u8,
        pb_i2c_reg_address: *mut u8,
        reg_addr_size: u32,
        pb_data: *mut u8,
        cb_size: u32,
        i2c_speed: u32,
        i2c_speed_khz: u32,
        port_id: u8,
        is_port_id_set: u32,
    }

    pub struct GigabyteGpuRgb {
        gpu_handle: *mut c_void,
        i2c_write: FnI2cOpEx,
        port_id: u8,
        is_port_id_set: u32,
        pub probe_reply: [u8; 4],
        last_color: Option<[u8; 3]>,
    }

    unsafe impl Send for GigabyteGpuRgb {}

    impl GigabyteGpuRgb {
        pub fn connect() -> Result<Self, String> {
            unsafe {
                let lib = LoadLibraryA(PCSTR(b"nvapi64.dll\0".as_ptr()))
                    .map_err(|e| format!("LoadLibrary nvapi64.dll failed: {e}"))?;
                let q_ptr = GetProcAddress(lib, PCSTR(b"nvapi_QueryInterface\0".as_ptr()))
                    .ok_or("nvapi_QueryInterface not found")?;
                let query: FnQueryInterface = std::mem::transmute(q_ptr);

                let init_fn: FnInitialize = std::mem::transmute(query(NVAPI_ID_INITIALIZE));
                if init_fn() != 0 {
                    return Err("NvAPI_Initialize failed".into());
                }
                let enum_fn: FnEnumPhysicalGpus =
                    std::mem::transmute(query(NVAPI_ID_ENUM_PHYSICAL_GPUS));
                let i2c_write: FnI2cOpEx = std::mem::transmute(query(NVAPI_ID_I2C_WRITE_EX));
                let i2c_read: FnI2cOpEx = std::mem::transmute(query(NVAPI_ID_I2C_READ_EX));

                let mut handles = [std::ptr::null_mut::<c_void>(); 64];
                let mut count: u32 = 0;
                if enum_fn(handles.as_mut_ptr(), &mut count) != 0 || count == 0 {
                    return Err("No NVIDIA GPU found".into());
                }
                let gpu_handle = handles[0];

                // Probe candidate I2C ports with OpenRGB's `0xAB` handshake
                let candidates: &[(u8, u32)] = &[(0, 0), (0, 1), (1, 1), (2, 1), (3, 1)];
                for &(pid, is_set) in candidates {
                    let mut probe_tx = [0xABu8, 0, 0, 0, 0, 0, 0, 0];
                    let mut info_w = NvI2cInfoV3 {
                        version: (std::mem::size_of::<NvI2cInfoV3>() as u32) | (3 << 16),
                        display_mask: 0,
                        is_ddc_port: 0,
                        i2c_dev_address: GIGABYTE_I2C_ADDR << 1,
                        pb_i2c_reg_address: std::ptr::null_mut(),
                        reg_addr_size: 0,
                        pb_data: probe_tx.as_mut_ptr(),
                        cb_size: 8,
                        i2c_speed: 0xFFFF,
                        i2c_speed_khz: 0,
                        port_id: pid,
                        is_port_id_set: is_set,
                    };
                    let mut unk: u32 = 0;
                    if i2c_write(gpu_handle, &mut info_w, &mut unk) == 0 {
                        let mut rx = [0u8; 4];
                        let mut info_r = NvI2cInfoV3 {
                            version: (std::mem::size_of::<NvI2cInfoV3>() as u32) | (3 << 16),
                            display_mask: 0,
                            is_ddc_port: 0,
                            i2c_dev_address: GIGABYTE_I2C_ADDR << 1,
                            pb_i2c_reg_address: std::ptr::null_mut(),
                            reg_addr_size: 0,
                            pb_data: rx.as_mut_ptr(),
                            cb_size: 4,
                            i2c_speed: 0xFFFF,
                            i2c_speed_khz: 0,
                            port_id: pid,
                            is_port_id_set: is_set,
                        };
                        if i2c_read(gpu_handle, &mut info_r, &mut unk) == 0
                            && rx[0] == 0xAB
                            && !(rx[1] == 0xAB && rx[2] == 0xAB && rx[3] == 0xAB)
                        {
                            return Ok(Self {
                                gpu_handle,
                                i2c_write,
                                port_id: pid,
                                is_port_id_set: is_set,
                                probe_reply: rx,
                                last_color: None,
                            });
                        }
                    }
                }

                Err("Gigabyte RGB Fusion 2 controller did not reply 0xAB on any NvAPI I2C port".into())
            }
        }

        fn i2c_write_block(&self, mut data: [u8; 8]) -> Result<(), String> {
            unsafe {
                let mut info = NvI2cInfoV3 {
                    version: (std::mem::size_of::<NvI2cInfoV3>() as u32) | (3 << 16),
                    display_mask: 0,
                    is_ddc_port: 0,
                    i2c_dev_address: GIGABYTE_I2C_ADDR << 1,
                    pb_i2c_reg_address: std::ptr::null_mut(),
                    reg_addr_size: 0,
                    pb_data: data.as_mut_ptr(),
                    cb_size: data.len() as u32,
                    i2c_speed: 0xFFFF,
                    i2c_speed_khz: 0,
                    port_id: self.port_id,
                    is_port_id_set: self.is_port_id_set,
                };
                let mut unk: u32 = 0;
                let st = (self.i2c_write)(self.gpu_handle, &mut info, &mut unk);
                if st != 0 {
                    return Err(format!("NvAPI_I2CWriteEx returned {st}"));
                }
                Ok(())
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

            let bri: u8 = if rgb == [0, 0, 0] { 0x00 } else { 0x63 };
            // Match OpenRGB's `RGBFusion2GPUController::SetMode` exact packet pairing per zone (0..=3):
            // each zone gets `0x88` (mode/speed/brightness/zone+1) immediately followed by its color register.
            for zone in 0u8..4u8 {
                let mode_pkt = [REG_MODE, MODE_STATIC, 0x02, bri, 0x00, zone + 1, 0x00, 0x00];
                self.i2c_write_block(mode_pkt)?;

                let color_pkt = match zone {
                    0 | 1 => [
                        REG_COLOR_LEFT_MID,
                        MODE_STATIC,
                        rgb[0],
                        rgb[1],
                        rgb[2],
                        rgb[0],
                        rgb[1],
                        rgb[2],
                    ],
                    2 => [REG_COLOR_RIGHT, MODE_STATIC, rgb[0], rgb[1], rgb[2], 0, 0, 0],
                    _ => [0x40, rgb[0], rgb[1], rgb[2], zone + 1, 0, 0, 0],
                };
                self.i2c_write_block(color_pkt)?;
            }

            self.last_color = Some(rgb);
            Ok(())
        }
    }
}

#[cfg(windows)]
pub use win_impl::GigabyteGpuRgb;

#[cfg(not(windows))]
pub struct GigabyteGpuRgb;
#[cfg(not(windows))]
impl GigabyteGpuRgb {
    pub fn connect() -> Result<Self, String> {
        Err("Windows only".into())
    }
    pub fn set_color(&mut self, _rgb: [u8; 3]) -> Result<(), String> {
        Ok(())
    }
}
