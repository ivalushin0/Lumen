pub mod asrock;
pub mod ene_dram;
pub mod gigabyte_gpu;
pub mod skydimo;

pub use asrock::AsrockPolychrome;
pub use ene_dram::EneDramRgb;
pub use gigabyte_gpu::GigabyteGpuRgb;
pub use skydimo::{
    build_adalight_frame, build_skydimo_classic_frame, build_skydimo_pro_frame, detect_ch340_port,
    list_serial_ports, LedConnection, SerialPortInfo,
};

#[cfg(test)]
mod hw_probe {
    use super::*;
    use hidapi::HidApi;
    use std::time::Duration;

    /// Comprehensive live hardware diagnostic:
    /// 1) Enumerates ALL USB HID devices with Product/Manufacturer/UsagePage/Usage
    /// 2) Tests ASRock Z790 (26CE:01A2) with exact OpenRGB packets (Cyan -> Green)
    /// 3) Tests Gigabyte RTX 4080 via nvapi64.dll (0x71) (Cyan -> Green)
    #[test]
    #[ignore]
    fn probe_all_hardware() {
        println!("=== 1. HID DEVICE ENUMERATION ===");
        if let Ok(api) = HidApi::new() {
            for d in api.device_list() {
                let vid = d.vendor_id();
                let pid = d.product_id();
                if matches!(vid, 0x26CE | 0x25A7 | 0x05AC | 0x3837 | 0x3142) {
                    println!(
                        "HID {:04X}:{:04X} iface={} usage_page=0x{:04X} usage=0x{:04X} mfg={:?} prod={:?}",
                        vid,
                        pid,
                        d.interface_number(),
                        d.usage_page(),
                        d.usage(),
                        d.manufacturer_string(),
                        d.product_string()
                    );
                }
            }
        }

        println!("=== 2. ASROCK Z790 POLYCHROME USB TEST ===");
        match AsrockPolychrome::connect() {
            Ok(mut asr) => {
                println!("ASROCK connected! Active zones ({}): {:?}", asr.zones.len(), asr.zones);
                asr.dump_raw_tables();
                println!("Setting ASRock to CYAN [0, 220, 255]...");
                println!("Result: {:?}", asr.set_all_zones([0, 220, 255]));
                asr.dump_raw_tables();
            }
            Err(e) => println!("ASROCK ERROR: {e}"),
        }

        println!("=== 3. GIGABYTE RTX 4080 NVAPI I2C TEST ===");
        match GigabyteGpuRgb::connect() {
            Ok(mut gpu) => {
                println!("GIGABYTE GPU NvAPI connected!");
                println!("Setting RTX 4080 to CYAN [0, 220, 255]...");
                println!("Result: {:?}", gpu.set_color([0, 220, 255]));
                std::thread::sleep(Duration::from_millis(1800));
                println!("Setting RTX 4080 to GREEN [0, 255, 80]...");
                println!("Result: {:?}", gpu.set_color([0, 255, 80]));
            }
            Err(e) => println!("GIGABYTE GPU ERROR: {e}"),
        }
        println!("=== 4. SMBUS 0x6A (ASRock Polychrome SMBus) READ-ONLY PROBE ===");
        println!("SMBus 0x6A reply: {:?}", EneDramRgb::probe_smbus_addr(0x6A));
    }
}
