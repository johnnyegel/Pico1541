#!/bin/sh
# Mutation testing on a PRIVATE mktemp -d copy of the workspace.
# Sources in the real workspace are never written. The baseline must pass first,
# and every planted single-line mutant must be caught by `cargo test`.
#   sh scripts/mutate.sh
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT INT TERM
REPO="$W/repo"
mkdir -p "$REPO"
cp -a "$ROOT/Cargo.toml" "$ROOT/Cargo.lock" "$ROOT/.cargo" \
      "$ROOT/crates" "$ROOT/tools" "$ROOT/flash-fs" "$REPO/"
export CARGO_TARGET_DIR="$W/target"

FILES="crates/pico1541-emulator/src/via6522.rs
crates/pico1541-emulator/src/systembus.rs
crates/racc6502v4/src/cpu.rs
crates/racc6502v4/src/opcodes.rs
crates/pico1541-emulator/src/drivemechanics.rs
crates/pico1541-manager/src/tasks/ui/virtual_directory.rs
crates/pico1541-manager/src/tasks/ui/browser.rs"

mkdir -p "$W/orig"
for f in $FILES; do
    mkdir -p "$W/orig/$(dirname "$f")"
    cp "$REPO/$f" "$W/orig/$f"
done
restore() { cp "$W/orig/$1" "$REPO/$1"; }

echo "== baseline cargo test on private copy =="
if ! (cd "$REPO" && timeout 180 cargo test >"$W/base.log" 2>&1); then
    echo "FAIL: baseline cargo test is red; mutants would be meaningless" >&2
    tail -80 "$W/base.log" >&2
    exit 2
fi
echo "ok: baseline passes"

missed=0
caught=0
total=0

mut() { # file old new label
    file=$1
    old=$2
    new=$3
    label=$4
    total=$((total + 1))
    python3 -I - "$REPO/$file" "$old" "$new" <<'PY' || { echo "*** $label: mutation site not found in $file" >&2; missed=1; restore "$file"; return; }
import sys
path, old, new = sys.argv[1:4]
s = open(path).read()
if old not in s:
    sys.exit(1)
open(path, "w").write(s.replace(old, new, 1))
PY
    printf "%-44s " "$label"
    rc=0
    (cd "$REPO" && timeout 45 cargo test >"$W/out.log" 2>&1) || rc=$?
    if [ "$rc" -eq 0 ]; then
        echo "NOT CAUGHT"
        missed=1
    elif [ "$rc" -eq 124 ]; then
        echo "caught (test timeout)"
        caught=$((caught + 1))
    elif grep -q "test result: FAILED" "$W/out.log"; then
        echo "caught"
        caught=$((caught + 1))
    else
        echo "INVALID MUTANT (no test failure; check compile/log)"
        tail -30 "$W/out.log"
        missed=1
    fi
    restore "$file"
}

# ── VIA6522 ──
mut crates/pico1541-emulator/src/via6522.rs \
    "let period = (self.t1l as u32) + 2;" \
    "let period = (self.t1l as u32) + 3;" \
    "VIA6522 T1 free-run N+2 -> N+3"
mut crates/pico1541-emulator/src/via6522.rs \
    "self.t1c = self.t1c.wrapping_sub(delta as u16);" \
    "self.t1c = self.t1c.wrapping_sub(delta as u16 + 1);" \
    "VIA6522 T1 one-shot off-by-one"
mut crates/pico1541-emulator/src/via6522.rs \
    "                (self.t2c & 0xFF) as u8
            }
            0x09 => (self.t2c >> 8) as u8, // T2C-H" \
    "                (self.t2c.wrapping_add(1) & 0xFF) as u8
            }
            0x09 => (self.t2c >> 8) as u8, // T2C-H" \
    "VIA6522 T2 latch/read off-by-one"
mut crates/pico1541-emulator/src/via6522.rs \
    "self.irq = pending != 0;" \
    "self.irq = false;" \
    "VIA6522 IRQ flag dropped"

# ── 6502 CPU ──
mut crates/racc6502v4/src/cpu.rs \
    "self.irq_delay_override = Some(prev_i != 0);" \
    "self.irq_delay_override = None;" \
    "6502 CLI 1-instruction IRQ delay removed"
mut crates/racc6502v4/src/opcodes.rs \
    "    {
        cpu.write(bus, ctx, offset, addr, val);
        offset += 1;
    };
    if val & 0x01 != 0 {
        cpu.p |= FLAG_C;
    } else {
        cpu.p &= !FLAG_C;
    }
    val >>= 1;
    {
        cpu.write(bus, ctx, offset, addr, val);
        offset += 1;
    };
    cpu.set_zn(val);
    cycles += 6;" \
    "    {
        cpu.write(bus, ctx, offset, addr, val ^ 0x01);
        offset += 1;
    };
    if val & 0x01 != 0 {
        cpu.p |= FLAG_C;
    } else {
        cpu.p &= !FLAG_C;
    }
    val >>= 1;
    {
        cpu.write(bus, ctx, offset, addr, val);
        offset += 1;
    };
    cpu.set_zn(val);
    cycles += 6;" \
    "6502 RMW dummy write corrupted"
mut crates/racc6502v4/src/opcodes.rs \
    "    cpu.a = val;
    cpu.set_zn(cpu.a);
    cycles += 4;
    if page_cross {
        cycles += 1;
    }
    cycles
}

#[allow(unused_variables, unused_assignments, unused_mut)]
#[link_section = \".core1_text\"]
#[inline(always)]
pub fn op_be" \
    "    cpu.a = val;
    cpu.set_zn(cpu.a);
    cycles += 4;
    if page_cross {
        cycles += 2;
    }
    cycles
}

#[allow(unused_variables, unused_assignments, unused_mut)]
#[link_section = \".core1_text\"]
#[inline(always)]
pub fn op_be" \
    "6502 page-cross cycle count off-by-one"

# ── Drive mechanics ──
mut crates/pico1541-emulator/src/drivemechanics.rs \
    "let bumped = (step < 0 && last_half_track_pos <= MIN_HALF_TRACK)" \
    "let bumped = (step < 0 && last_half_track_pos < MIN_HALF_TRACK)" \
    "stepper stop boundary off by one half-track"
mut crates/pico1541-emulator/src/drivemechanics.rs \
    "    pub fn is_write_protected(&self) -> bool {
        self.track_handle.is_write_protected()
    }" \
    "    pub fn is_write_protected(&self) -> bool {
        true
    }" \
    "write-protect sensor never changes state"
mut crates/pico1541-emulator/src/systembus.rs \
    "let is_so_enabled = (pcr_ca2 & 0b0000_1010) == 0b0000_1010;" \
    "let is_so_enabled = (pcr_ca2 & 0b0000_1010) == (pcr_ca2 & 0b0000_1010);" \
    "SOE ignored (SO pulses unconditionally)"

# ── UI browser cache/navigation ──
mut crates/pico1541-manager/src/tasks/ui/virtual_directory.rs \
    "        if active_children_matches(self.current_path.as_str(), self.use_internal).await {
            let guard = ACTIVE_CHILDREN.lock().await;
            if !guard.is_empty() {
                let start_idx = block_idx * 16;" \
    "        if true {
            let guard = ACTIVE_CHILDREN.lock().await;
            if !guard.is_empty() {
                let start_idx = block_idx * 16;" \
    "browser ignores ACTIVE_CHILDREN_OWNER"
mut crates/pico1541-manager/src/tasks/ui/browser.rs \
    "                    ) {
                        continue;
                    }
                    break MenuEvent::LocationChanged;" \
    "                    ) {
                        let _ = menu.set_cursor(0);
                        cursor = 0;
                        continue;
                    }
                    break MenuEvent::LocationChanged;" \
    "browser resets cursor to 0 on LocationChanged"

# Verify the real workspace sources are untouched.
for f in $FILES; do
    if ! cmp -s "$W/orig/$f" "$ROOT/$f"; then
        echo "FAIL: live source changed during mutation run: $f" >&2
        exit 3
    fi
done

if [ "$missed" -ne 0 ]; then
    echo "FAIL: $caught of $total mutants caught; at least one survived or was invalid" >&2
    exit 1
fi
echo "PASS: every mutant caught ($caught/$total); live sources untouched"
