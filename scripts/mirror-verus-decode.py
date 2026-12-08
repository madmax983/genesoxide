#!/usr/bin/env python3
"""Regenerates the mirrored half of verus/decode.rs from cpu/decode.rs.

verus/decode.rs has two parts. Above MARKER: the hand-written specs (EA
index tables, group table, the properties). Below it: the runtime decoder,
copied verbatim except for the changes Verus needs (no doc comments or
attributes, no `const fn`, `u16`-typed shift amounts, contracts on each
function, and a few bit-vector facts). Run after any change to
cpu/decode.rs; CI fails if the committed mirror is stale.

Usage: scripts/mirror-verus-decode.py [--check]
"""
import pathlib
import re
import sys
ROOT = pathlib.Path(__file__).resolve().parent.parent
RUNTIME = ROOT / 'crates/genesoxide-core/src/cpu/decode.rs'
TARGET = ROOT / 'verus/decode.rs'
MARKER = '// ── Mirrored from cpu/decode.rs by scripts/mirror-verus-decode.py; do not edit below. ──\n'

src = RUNTIME.read_text()
code=src[:src.index('#[cfg(test)]')]
# strip module docs, doc comments, attributes
lines=[]
for l in code.split('\n'):
    st=l.strip()
    if st.startswith(('//!', '///', '#[', '#![')):
        continue
    lines.append(l)
code='\n'.join(lines)
# before the cuts below, which search for `pub fn decode_ea(`
code=code.replace('const fn','fn')
# drop AddressingMode enum and decode_ea (not part of the proof)
a=code.index('pub enum AddressingMode'); b=code.index('}\n',a)+2
code=code[:a]+code[b:]
a=code.index('pub fn decode_ea('); b=code.index('\n}\n',a)+3
code=code[:a]+code[b:]
code=re.sub(r'>> (\d+)\b', r'>> \1u16', code)

def sig(name_sig, extra):
    global code
    assert name_sig in code, name_sig
    code=code.replace(name_sig, name_sig.rstrip(' {')+'\n'+extra+'\n{',1)

sig('pub fn ea_allowed(class: EaClass, mode: u8, reg: u8) -> bool {',
'''    requires
        mode < 8,
        reg < 8,
    ensures
        r == class_admits(class, ea_index(mode, reg)),''')
code=code.replace('pub fn ea_allowed(class: EaClass, mode: u8, reg: u8) -> bool\n','pub fn ea_allowed(class: EaClass, mode: u8, reg: u8) -> (r: bool)\n')
sig('pub fn ea_class(instr: &Instruction, opcode: u16) -> Option<EaClass> {',
'''    ensures
        r == ea_class_spec(*instr, opcode),''')
code=code.replace('pub fn ea_class(instr: &Instruction, opcode: u16) -> Option<EaClass>\n','pub fn ea_class(instr: &Instruction, opcode: u16) -> (r: Option<EaClass>)\n')
sig('pub fn decode(opcode: u16) -> Instruction {',
'''    ensures
        (r == Instruction::LineA) <==> opcode >> 12u16 == 0xA,
        (r == Instruction::LineF) <==> opcode >> 12u16 == 0xF,
        in_group(r, opcode >> 12u16),
        ea_ok(r, opcode),
        move_dst_ok(r, opcode),''')
code=code.replace('pub fn decode(opcode: u16) -> Instruction\n','pub fn decode(opcode: u16) -> (r: Instruction)\n')
code=code.replace('''    let reg = (opcode & 7) as u8;
    match ea_class(&instr, opcode) {''','''    let reg = (opcode & 7) as u8;
    assert((opcode >> 3u16) & 7u16 <= 7u16) by (bit_vector);
    assert(opcode & 7u16 <= 7u16) by (bit_vector);
    match ea_class(&instr, opcode) {''')
sig('fn decode_fields(opcode: u16) -> Instruction {',
'''    ensures
        (r == Instruction::LineA) <==> opcode >> 12u16 == 0xA,
        (r == Instruction::LineF) <==> opcode >> 12u16 == 0xF,
        in_group(r, opcode >> 12u16),
        move_dst_ok(r, opcode),''')
code=code.replace('fn decode_fields(opcode: u16) -> Instruction\n','fn decode_fields(opcode: u16) -> (r: Instruction)\n')
code=code.replace('''    let group = opcode >> 12u16;
''','''    let group = opcode >> 12u16;
    assert(opcode >> 12u16 <= 15u16) by (bit_vector);
''')
groups={'decode_group0':'0','decode_group4':'4','decode_group5':'5','decode_group6':'6','decode_group8':'8','decode_group9':'9','decode_group_b':'0xB','decode_group_c':'0xC','decode_group_d':'0xD','decode_group_e':'0xE'}
for f,g in groups.items():
    s0=f'fn {f}(opcode: u16) -> Instruction {{'
    sig(s0, f'''    ensures
        in_group(r, {g}),''')
    code=code.replace(f'fn {f}(opcode: u16) -> Instruction\n',f'fn {f}(opcode: u16) -> (r: Instruction)\n')
sig('fn decode_move(opcode: u16) -> Instruction {',
'''    requires
        1 <= opcode >> 12u16 <= 3,
    ensures
        in_group(r, opcode >> 12u16),
        move_dst_ok(r, opcode),''')
code=code.replace('fn decode_move(opcode: u16) -> Instruction\n','fn decode_move(opcode: u16) -> (r: Instruction)\n')
code=code.replace('''    let dst_reg = ((opcode >> 9u16) & 7) as u8;
''','''    let dst_reg = ((opcode >> 9u16) & 7) as u8;
    assert((opcode >> 6u16) & 7u16 <= 7u16) by (bit_vector);
    assert((opcode >> 9u16) & 7u16 <= 7u16) by (bit_vector);
''')
# ea_class_spec: same body as ea_class, as a spec fn
a=code.index('pub fn ea_class('); body_start=code.index('{\n',code.index('ensures',a))+2
b=code.index('\n}\n',body_start)
body=code[body_start:b]
spec='pub open spec fn ea_class_spec(instr: Instruction, opcode: u16) -> Option<EaClass> {\n'+body+'\n}\n\n'
existing = TARGET.read_text()
header = existing[: existing.index(MARKER) + len(MARKER)]
out = header + '\n' + spec + code.strip() + '\n\nfn main() {\n}\n\n} // verus!\n'
out = re.sub(r'\n{3,}', '\n\n', out)
if '--check' in sys.argv:
    if out != existing:
        sys.exit('verus/decode.rs is stale: run scripts/mirror-verus-decode.py')
else:
    TARGET.write_text(out)
