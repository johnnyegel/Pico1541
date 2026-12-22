mod common;

use pico1541_common::iec_com::{IecComHostBus, IecCommander};
use pico1541_common::magnetic_surface::SoftwareMagneticSurface;
use pico1541_emulator::Emulator;
use pollster::block_on;

struct BoundedIecBridge<'a> {
    drive: &'a mut Emulator<common::TestBridge, SoftwareMagneticSurface>,
    bridge: &'a mut common::TestBridge,
    remaining_cycles: u32,
}

impl<'a> IecComHostBus for BoundedIecBridge<'a> {
    fn set_atn(&mut self, assert: bool) {
        self.bridge.set_atn(assert);
    }
    fn set_clk(&mut self, assert: bool) {
        self.bridge.set_clk(assert);
    }
    fn set_data(&mut self, assert: bool) {
        self.bridge.set_data(assert);
    }
    fn get_clk(&self) -> bool {
        self.bridge.drive_iec.get_clk()
    }
    fn get_data(&self) -> bool {
        self.bridge.drive_iec.get_data()
    }
    fn trace_state(&self, _tag: &str) {}

    async fn delay_us(&mut self, us: u32) {
        if self.remaining_cycles == 0 {
            return;
        }
        let cycles = (us as u32).min(self.remaining_cycles);
        let start = self.drive.cycles;
        while self.drive.cycles.wrapping_sub(start) < cycles {
            self.drive.tick(self.bridge);
        }
        self.remaining_cycles -= cycles;
    }
}

#[test]
fn test_device_ids_8_9_11_respond_only_to_configured_id() {
    for &id in &[8u8, 9, 11] {
        let (mut drive, mut bridge) = common::setup_drive(true, id);

        // The configured device responds to its own address.
        let mut status = Vec::new();
        block_on(async {
            let mut bus = common::IecTestBridge {
                drive: &mut drive,
                bridge: &mut bridge,
            };
            IecCommander::new(&mut bus)
                .open(id, 15)
                .receive(|b| status.push(b))
                .await
        })
        .unwrap_or_else(|e| panic!("Drive ID {} did not answer: {:?}", id, e));
        let status = String::from_utf8_lossy(&status);
        assert!(
            status.starts_with("73,"),
            "Drive ID {} expected power-on status 73, got {:?}",
            id,
            status
        );

        // Other IDs must be ignored (no acknowledgement / timeout).
        for &wrong in &[8u8, 9, 11] {
            if wrong == id {
                continue;
            }
            let result = block_on(async {
                let mut bus = BoundedIecBridge {
                    drive: &mut drive,
                    bridge: &mut bridge,
                    remaining_cycles: 80_000,
                };
                IecCommander::new(&mut bus)
                    .open(wrong, 15)
                    .send(b"I")
                    .execute()
                    .await
            });
            assert!(
                result.is_err(),
                "Drive ID {} must ignore commands addressed to ID {}",
                id,
                wrong
            );
        }
    }
}
