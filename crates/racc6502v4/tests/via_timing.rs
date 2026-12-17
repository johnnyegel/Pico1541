use racc6502v4::{bus::Bus, cpu::CPU};
use std::vec::Vec;

#[derive(Debug, PartialEq, Eq)]
enum Access {
    Read { addr: u16, cycle: u32 },
    Write { addr: u16, value: u8, cycle: u32 },
}

struct CycleTrackingBus {
    mem: [u8; 65536],
    accesses: Vec<Access>,
}

impl CycleTrackingBus {
    fn new() -> Self {
        Self {
            mem: [0; 65536],
            accesses: Vec::new(),
        }
    }
}

impl Bus for CycleTrackingBus {
    type Ctx = ();

    fn read(&mut self, _ctx: &mut (), addr: u16, cycle: u32) -> u8 {
        self.accesses.push(Access::Read { addr, cycle });
        self.mem[addr as usize]
    }

    fn write(&mut self, _ctx: &mut (), addr: u16, value: u8, cycle: u32) {
        self.accesses.push(Access::Write { addr, value, cycle });
        self.mem[addr as usize] = value;
    }

    fn get_instruction_ptr(&self, addr: u16) -> *const u8 {
        &self.mem[addr as usize]
    }
}

#[test]
fn test_via_instruction_timing() {
    // Tests for specific absolute memory access instructions
    // commonly used for accessing the VIA chip (e.g. at $1800)
    // to ensure the exact cycle of bus access is correctly reported.

    // Test LDA $1800 (opcode $AD)
    {
        let mut bus = CycleTrackingBus::new();
        let mut cpu = CPU::new();
        bus.mem[0] = 0xAD;
        bus.mem[1] = 0x00;
        bus.mem[2] = 0x18;
        cpu.pc = 0;

        let cycles = cpu.step(&mut bus, &mut ());
        assert_eq!(cycles, 4, "LDA absolute should take 4 cycles");
        // LDA absolute bus access happens on the 4th cycle (relative cycle 3)
        assert_eq!(
            bus.accesses,
            vec![Access::Read {
                addr: 0x1800,
                cycle: 3
            }]
        );
    }

    // Test STA $1800 (opcode $8D)
    {
        let mut bus = CycleTrackingBus::new();
        let mut cpu = CPU::new();
        bus.mem[0] = 0x8D;
        bus.mem[1] = 0x00;
        bus.mem[2] = 0x18;
        cpu.pc = 0;
        cpu.a = 0x42;

        let cycles = cpu.step(&mut bus, &mut ());
        assert_eq!(cycles, 4, "STA absolute should take 4 cycles");
        assert_eq!(
            bus.accesses,
            vec![Access::Write {
                addr: 0x1800,
                value: 0x42,
                cycle: 3
            }]
        );
    }

    // Test EOR $1800 (opcode $4D)
    {
        let mut bus = CycleTrackingBus::new();
        let mut cpu = CPU::new();
        bus.mem[0] = 0x4D;
        bus.mem[1] = 0x00;
        bus.mem[2] = 0x18;
        bus.mem[0x1800] = 0x55;
        cpu.pc = 0;
        cpu.a = 0xAA;

        let cycles = cpu.step(&mut bus, &mut ());
        assert_eq!(cycles, 4, "EOR absolute should take 4 cycles");
        assert_eq!(
            bus.accesses,
            vec![Access::Read {
                addr: 0x1800,
                cycle: 3
            }]
        );
        assert_eq!(cpu.a, 0xFF, "EOR result incorrect");
    }

    // Test BIT $1800 (opcode $2C)
    {
        let mut bus = CycleTrackingBus::new();
        let mut cpu = CPU::new();
        bus.mem[0] = 0x2C;
        bus.mem[1] = 0x00;
        bus.mem[2] = 0x18;
        bus.mem[0x1800] = 0x80;
        cpu.pc = 0;
        cpu.a = 0xFF;

        let cycles = cpu.step(&mut bus, &mut ());
        assert_eq!(cycles, 4, "BIT absolute should take 4 cycles");
        assert_eq!(
            bus.accesses,
            vec![Access::Read {
                addr: 0x1800,
                cycle: 3
            }]
        );
        // BIT sets N flag to bit 7 (which is 1)
        assert_eq!(cpu.p & 0x80, 0x80, "BIT flag N not set");
    }

    // Test LSR $1800 (opcode $4E) — NMOS RMW dummy write + exact cycle offsets
    {
        let mut bus = CycleTrackingBus::new();
        let mut cpu = CPU::new();
        bus.mem[0] = 0x4E;
        bus.mem[1] = 0x00;
        bus.mem[2] = 0x18;
        bus.mem[0x1800] = 0x04;
        cpu.pc = 0;

        let cycles = cpu.step(&mut bus, &mut ());
        assert_eq!(cycles, 6, "LSR absolute should take 6 cycles");
        assert_eq!(
            bus.accesses,
            vec![
                Access::Read {
                    addr: 0x1800,
                    cycle: 3
                },
                Access::Write {
                    addr: 0x1800,
                    value: 0x04, // NMOS dummy write of unmodified value
                    cycle: 4
                },
                Access::Write {
                    addr: 0x1800,
                    value: 0x02, // Modified value
                    cycle: 5
                },
            ]
        );
    }

    // Test STA $1800,X (opcode $9D) — Write occurs on cycle 4 after dummy fixup read
    {
        let mut bus = CycleTrackingBus::new();
        let mut cpu = CPU::new();
        bus.mem[0] = 0x9D;
        bus.mem[1] = 0x00;
        bus.mem[2] = 0x18;
        cpu.pc = 0;
        cpu.x = 0x02;
        cpu.a = 0x77;

        let cycles = cpu.step(&mut bus, &mut ());
        assert_eq!(cycles, 5, "STA abs,X should take 5 cycles");
        assert_eq!(
            bus.accesses,
            vec![Access::Write {
                addr: 0x1802,
                value: 0x77,
                cycle: 4
            }]
        );
    }

    // Test LDA $18FF,X (opcode $BD, page cross) — Read occurs on cycle 4
    {
        let mut bus = CycleTrackingBus::new();
        let mut cpu = CPU::new();
        bus.mem[0] = 0xBD;
        bus.mem[1] = 0xFF;
        bus.mem[2] = 0x18;
        bus.mem[0x1900] = 0xAB;
        cpu.pc = 0;
        cpu.x = 0x01;

        let cycles = cpu.step(&mut bus, &mut ());
        assert_eq!(cycles, 5, "LDA abs,X with page cross should take 5 cycles");
        assert_eq!(
            bus.accesses,
            vec![Access::Read {
                addr: 0x1900,
                cycle: 4
            }]
        );
        assert_eq!(cpu.a, 0xAB);
    }
}

#[test]
fn test_cli_one_instruction_irq_delay() {
    use racc6502v4::cpu::{Interrupt, FLAG_I};

    let mut bus = CycleTrackingBus::new();
    let mut cpu = CPU::new();

    // $0200: CLI ($58)
    // $0201: NOP ($EA)  <-- must execute BEFORE IRQ is taken!
    // $0202: NOP ($EA)
    bus.mem[0x0200] = 0x58;
    bus.mem[0x0201] = 0xEA;
    bus.mem[0x0202] = 0xEA;
    // IRQ vector -> $0400
    bus.mem[0xFFFE] = 0x00;
    bus.mem[0xFFFF] = 0x04;

    cpu.pc = 0x0200;
    cpu.p |= FLAG_I;

    // 1. Execute CLI (clears I, sets 1-instruction delay)
    cpu.pending_interrupt = Some(Interrupt::Irq);
    let c1 = cpu.step(&mut bus, &mut ());
    assert_eq!(c1, 2);
    assert_eq!(cpu.pc, 0x0201);
    assert_eq!(cpu.p & FLAG_I, 0);

    // 2. Next step with IRQ pending must execute NOP at $0201, NOT jump to $0400 yet
    cpu.pending_interrupt = Some(Interrupt::Irq);
    let c2 = cpu.step(&mut bus, &mut ());
    assert_eq!(c2, 2);
    assert_eq!(cpu.pc, 0x0202);

    // 3. Following step takes the IRQ and jumps to $0400
    cpu.pending_interrupt = Some(Interrupt::Irq);
    let c3 = cpu.step(&mut bus, &mut ());
    assert_eq!(c3, 7);
    assert_eq!(cpu.pc, 0x0400);
    assert_ne!(cpu.p & FLAG_I, 0);
}
