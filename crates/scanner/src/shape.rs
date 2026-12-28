//! Recognises a function whose code changed a little, as it does when the compiler gives it other registers
//! or another stack frame.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fmt;
use std::sync::OnceLock;

use iced_x86::{
    Code, Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic,
    OpAccess, OpKind, Register,
};

use crate::{FunctionRange, Rva, ScanError, Scanner};

/// How alike two functions have to be, from 0 to 1.
const ALIKE: f32 = 0.8;
/// How much less alike the second best has to be.
const LEAD: f32 = 0.1;
/// Shorter ones look like too many others, so none of their instructions may be of another kind.
const SHORT: usize = 40;
/// Even shorter ones are not searched for at all.
const TOO_SHORT: usize = 16;
/// Instructions on both sides of a call that have to be the same for it to be the same call.
const AROUND: usize = 2;

/// What may have changed in a function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tolerance {
    /// Nothing. For code whose stack frame or instructions we know places in.
    Exact,
    /// Registers, the stack frame and some instructions, but no offset in a structure and no constant.
    SameLayout,
    /// Those too. For a function that gets nothing whose layout we rely on.
    SameArguments,
}

/// A function's instructions without their operands, and what it does with its arguments and structures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shape {
    /// The kind of each instruction and its length.
    code: Vec<(u16, u8)>,
    /// A hash of the arguments that it reads, with their sizes.
    arguments: u64,
    /// A hash of the offsets and constants that it uses, whatever their order.
    layout: u64,
    size: u32,
}

/// What [`Scanner::find_similar`] looks for.
pub struct Wanted<'a> {
    pub shape: &'a Shape,
    pub tolerance: Tolerance,
    /// A text that it has to load.
    pub text: Option<&'a str>,
}

impl Shape {
    /// Whether `other` may be this function in another build.
    pub fn accepts(&self, other: &Shape, tolerance: Tolerance) -> bool {
        self.fits(other, tolerance) && self.alike(&self.triples(), other, &other.triples()) >= ALIKE
    }

    /// How alike the instructions are, given the triples of both.
    fn alike(&self, triples: &[u64], other: &Shape, others: &[u64]) -> f32 {
        if self.code.len() < SHORT {
            f32::from(u8::from(self.kinds().eq(other.kinds())))
        } else {
            likeness(triples, others)
        }
    }

    fn fits(&self, other: &Shape, tolerance: Tolerance) -> bool {
        self.arguments == other.arguments
            && match tolerance {
                Tolerance::Exact => false,
                Tolerance::SameLayout => self.layout == other.layout,
                Tolerance::SameArguments => true,
            }
    }

    fn kinds(&self) -> impl Iterator<Item = u16> + '_ {
        self.code.iter().map(|(kind, _)| *kind)
    }

    /// Each three instructions in a row, sorted.
    fn triples(&self) -> Vec<u64> {
        let mut triples: Vec<u64> = self
            .code
            .windows(3)
            .map(|w| u64::from(w[0].0) << 32 | u64::from(w[1].0) << 16 | u64::from(w[2].0))
            .collect();
        triples.sort_unstable();
        triples
    }

    /// Which instruction starts `at` bytes after the function's start.
    fn index_of(&self, at: u32) -> Option<usize> {
        let mut start = 0;
        self.code.iter().position(|(_, len)| {
            let here = start == at;
            start += u32::from(*len);
            here
        })
    }

    fn offset_of(&self, index: usize) -> u32 {
        self.code[..index]
            .iter()
            .map(|(_, len)| u32::from(*len))
            .sum()
    }

    /// Where the instruction `at` bytes after the start is in `other`. `None` if those around it changed.
    pub fn same_place(&self, other: &Shape, at: u32) -> Option<u32> {
        let index = self.index_of(at)?;
        let pairs = pairs(
            &self.kinds().collect::<Vec<_>>(),
            &other.kinds().collect::<Vec<_>>(),
        );
        let there = pairs[index]?;
        let around = index.checked_sub(AROUND)?..=index + AROUND;
        let unchanged = around.clone().all(|near| {
            pairs.get(near).copied().flatten().map(|to| to + index) == Some(there + near)
        });
        unchanged.then(|| other.offset_of(there))
    }

    /// Reads what [`fmt::Display`] wrote.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split(' ');
        let mut number = || u64::from_str_radix(parts.next()?, 16).ok();
        let (size, arguments, layout) = (u32::try_from(number()?).ok()?, number()?, number()?);
        let code = parts.next()?;
        if !code.is_ascii() || !code.len().is_multiple_of(6) {
            return None;
        }
        let code = (0..code.len())
            .step_by(6)
            .map(|at| {
                let kind = u16::from_str_radix(&code[at..at + 4], 16).ok()?;
                Some((kind, u8::from_str_radix(&code[at + 4..at + 6], 16).ok()?))
            })
            .collect::<Option<_>>()?;
        Some(Self {
            code,
            arguments,
            layout,
            size,
        })
    }
}

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:x} {:016x} {:016x} ",
            self.size, self.arguments, self.layout
        )?;
        self.code
            .iter()
            .try_for_each(|(kind, len)| write!(f, "{kind:04x}{len:02x}"))
    }
}

/// The share of what two sorted lists have in common.
fn likeness(a: &[u64], b: &[u64]) -> f32 {
    let (mut i, mut j, mut common) = (0, 0, 0usize);
    while let (Some(x), Some(y)) = (a.get(i), b.get(j)) {
        match x.cmp(y) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                common += 1;
                i += 1;
                j += 1;
            }
        }
    }
    2.0 * common as f32 / (a.len() + b.len()).max(1) as f32
}

/// For each of `a` its partner in `b`, by their longest common subsequence.
fn pairs(a: &[u16], b: &[u16]) -> Vec<Option<usize>> {
    let width = b.len() + 1;
    let mut longest = vec![0u32; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            longest[i * width + j] = if a[i] == b[j] {
                longest[(i + 1) * width + j + 1] + 1
            } else {
                longest[(i + 1) * width + j].max(longest[i * width + j + 1])
            };
        }
    }
    let mut partners = vec![None; a.len()];
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            partners[i] = Some(j);
            i += 1;
            j += 1;
        } else if longest[(i + 1) * width + j] >= longest[i * width + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    partners
}

fn hash(bytes: impl IntoIterator<Item = u8>) -> u64 {
    bytes.into_iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

/// A number for the kind of an instruction, from its name, so that it lasts longer than a version of the
/// decoder. Short and near jumps are the same.
fn kind(instruction: &Instruction) -> u16 {
    static KINDS: OnceLock<Vec<u16>> = OnceLock::new();
    let kinds = KINDS.get_or_init(|| {
        Code::values()
            .map(|code| {
                let jump = code.is_jcc_short_or_near() || code.is_jmp_short_or_near();
                let name = if jump {
                    format!("{:?}", code.mnemonic())
                } else {
                    format!("{code:?}")
                };
                let hash = hash(name.into_bytes());
                (hash ^ hash >> 16 ^ hash >> 32 ^ hash >> 48) as u16
            })
            .collect()
    });
    kinds[instruction.code() as usize]
}

/// The registers that arguments come in, by their number.
fn argument(register: Register) -> Option<u64> {
    Some(match register.full_register() {
        Register::RCX => 0,
        Register::RDX => 1,
        Register::R8 => 2,
        Register::R9 => 3,
        Register::ZMM0 => 4,
        Register::ZMM1 => 5,
        Register::ZMM2 => 6,
        Register::ZMM3 => 7,
        _ => return None,
    })
}

/// Where a function's stack registers point, counted from what `rsp` is at its start.
#[derive(Default)]
struct Frame {
    rsp: i64,
    /// `None` while `rbp` is a register like any other.
    rbp: Option<i64>,
    /// The size of a large frame, which goes through `eax`.
    large: Option<i64>,
}

impl Frame {
    /// The place in the frame that a memory operand means.
    fn place(&self, instruction: &Instruction) -> Option<i64> {
        let base = match instruction.memory_base() {
            Register::RSP => self.rsp,
            Register::RBP => self.rbp?,
            _ => return None,
        };
        Some(base.wrapping_add(instruction.memory_displacement64() as i64))
    }

    /// Follows the start of a function. True if the instruction is about nothing but the frame.
    fn step(&mut self, instruction: &Instruction) -> bool {
        let to = |register| {
            instruction.op_count() == 2
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register() == register
        };
        let by_number = instruction.op_count() == 2 && is_immediate(instruction.op1_kind());
        match instruction.mnemonic() {
            Mnemonic::Push => self.rsp -= 8,
            Mnemonic::Mov if to(Register::EAX) && by_number => {
                self.large = Some(instruction.immediate(1) as i64);
                return self.large >= Some(0x1000) && self.rbp.is_none();
            }
            Mnemonic::Sub if to(Register::RSP) => {
                let size = if by_number {
                    Some(instruction.immediate(1) as i64)
                } else {
                    self.large
                };
                self.rsp -= size.unwrap_or(0);
                return true;
            }
            Mnemonic::Add | Mnemonic::And if to(Register::RSP) => return true,
            Mnemonic::Lea if to(Register::RBP) && instruction.memory_base() == Register::RSP => {
                self.rbp = self.place(instruction);
            }
            Mnemonic::Mov
                if to(Register::RBP)
                    && instruction.op1_kind() == OpKind::Register
                    && instruction.op1_register() == Register::RSP =>
            {
                self.rbp = Some(self.rsp);
            }
            _ => {}
        }
        false
    }
}

fn is_immediate(kind: OpKind) -> bool {
    matches!(
        kind,
        OpKind::Immediate8
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate64
            | OpKind::Immediate8to16
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate32to64
    )
}

impl Scanner<'_> {
    pub fn shape(&self, range: FunctionRange) -> Result<Shape, ScanError> {
        let bytes = self
            .image()
            .bytes(range.start.0..range.end.0)
            .ok_or(ScanError::Outside)?;
        let mut decoder =
            Decoder::with_ip(64, bytes, u64::from(range.start.0), DecoderOptions::NONE);
        let mut instruction = Instruction::default();
        let mut info = InstructionInfoFactory::new();
        let mut code = Vec::with_capacity(bytes.len() / 4);
        let mut frame = Frame::default();
        // Until the first call, the registers still hold the arguments that nothing was written over.
        let mut untouched = Some([true; 8]);
        let mut arguments = BTreeSet::new();
        let mut layout = BTreeSet::new();
        while decoder.can_decode() {
            decoder.decode_out(&mut instruction);
            code.push((kind(&instruction), instruction.len() as u8));

            if let Some(whole) = &mut untouched {
                let used = info.info(&instruction).used_registers();
                for register in used {
                    let Some(n) = argument(register.register()) else {
                        continue;
                    };
                    let reads = matches!(
                        register.access(),
                        OpAccess::Read
                            | OpAccess::CondRead
                            | OpAccess::ReadWrite
                            | OpAccess::ReadCondWrite
                    );
                    if reads && whole[n as usize] {
                        arguments.insert((n, register.register().size() as u64));
                    }
                }
                for register in used {
                    if let Some(n) = argument(register.register())
                        && !matches!(register.access(), OpAccess::Read | OpAccess::CondRead)
                    {
                        whole[n as usize] = false;
                    }
                }
                // The call that makes room for a large frame leaves them alone.
                let probe = frame.rbp.is_none() && frame.large >= Some(0x1000);
                let ends = match instruction.flow_control() {
                    FlowControl::Next | FlowControl::ConditionalBranch => false,
                    FlowControl::Call => !probe,
                    _ => true,
                };
                if ends {
                    untouched = None;
                }
            }

            if frame.step(&instruction) {
                continue;
            }
            for operand in 0..instruction.op_count() {
                let kind = instruction.op_kind(operand);
                if is_immediate(kind) {
                    layout.insert((0u64, instruction.immediate(operand)));
                } else if kind == OpKind::Memory && !instruction.is_ip_rel_memory_operand() {
                    match frame.place(&instruction) {
                        // Behind the way back and the room for four registers.
                        Some(place) if place >= 0x28 => drop(arguments.insert((8, place as u64))),
                        Some(_) => {}
                        None => {
                            layout.insert((1, instruction.memory_displacement64()));
                        }
                    }
                }
            }
        }
        let hash_of = |set: BTreeSet<(u64, u64)>| {
            hash(
                set.into_iter()
                    .flat_map(|(what, value)| [what, value])
                    .flat_map(u64::to_le_bytes),
            )
        };
        Ok(Shape {
            code,
            arguments: hash_of(arguments),
            layout: hash_of(layout),
            size: range.size(),
        })
    }

    /// For each of `wanted` the one function that may be it. All are looked for at once, since this reads
    /// much of the program.
    pub fn find_similar(&self, wanted: &[Wanted]) -> Vec<Result<Rva, ScanError>> {
        let wanted: Vec<(&Wanted, Vec<u64>)> = wanted
            .iter()
            .map(|wanted| (wanted, wanted.shape.triples()))
            .collect();
        let near = |size: u32, wanted: &Wanted| {
            let (size, like) = (u64::from(size), u64::from(wanted.shape.size));
            wanted.shape.code.len() >= TOO_SHORT && size * 4 >= like * 3 && size * 3 <= like * 4
        };
        let functions: Vec<FunctionRange> = self
            .image()
            .fragments()
            .filter(|function| {
                wanted
                    .iter()
                    .any(|(wanted, _)| near(function.size(), wanted))
            })
            .collect();
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        // Large functions lie together, so each thread takes a few at a time.
        let next = std::sync::atomic::AtomicUsize::new(0);
        const SHARE: usize = 256;
        let search = || -> Result<Vec<(usize, f32, Rva)>, ScanError> {
            let mut hits = Vec::new();
            loop {
                let share = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(functions) = functions.chunks(SHARE).nth(share) else {
                    return Ok(hits);
                };
                self.in_time()?;
                for function in functions {
                    let shape = self.shape(*function)?;
                    let mut triples = None;
                    for (n, (wanted, like)) in wanted.iter().enumerate() {
                        if !near(function.size(), wanted)
                            || !wanted.shape.fits(&shape, wanted.tolerance)
                        {
                            continue;
                        }
                        let others = triples.get_or_insert_with(|| shape.triples());
                        let alike = wanted.shape.alike(like, &shape, others);
                        if alike >= ALIKE - LEAD
                            && wanted.text.is_none_or(|text| self.loads(*function, text))
                        {
                            hits.push((n, alike, function.start));
                        }
                    }
                }
            }
        };
        let parts: Result<Vec<_>, ScanError> = std::thread::scope(|scope| {
            let running: Vec<_> = (0..threads).map(|_| scope.spawn(search)).collect();
            running
                .into_iter()
                .map(|part| part.join().unwrap_or(Err(ScanError::NotFound)))
                .collect()
        });
        let hits = match parts {
            Ok(parts) => parts.concat(),
            Err(error) => return wanted.iter().map(|_| Err(error.clone())).collect(),
        };
        (0..wanted.len())
            .map(|n| {
                let mut hits: Vec<(f32, Rva)> = hits
                    .iter()
                    .filter(|(of, ..)| *of == n)
                    .map(|(_, alike, at)| (*alike, *at))
                    .collect();
                hits.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
                match hits[..] {
                    [(best, at), (second, other), ..] if best >= ALIKE && best - second < LEAD => {
                        Err(ScanError::Ambiguous(at, other))
                    }
                    [(best, at), ..] if best >= ALIKE => Ok(at),
                    _ => Err(ScanError::NotFound),
                }
            })
            .collect()
    }

    /// Whether a `lea` in the function loads this text.
    fn loads(&self, function: FunctionRange, text: &str) -> bool {
        let Some(code) = self.image().bytes(function.start.0..function.end.0) else {
            return false;
        };
        let start = u64::from(function.start.0);
        Decoder::with_ip(64, code, start, DecoderOptions::NONE)
            .iter()
            .filter(|i| i.mnemonic() == Mnemonic::Lea && i.is_ip_rel_memory_operand())
            .filter_map(|i| u32::try_from(i.ip_rel_memory_address()).ok())
            .any(|to| {
                self.image().bytes(to..to.saturating_add(text.len() as u32))
                    == Some(text.as_bytes())
            })
    }

    /// Where the call goes that is `at` bytes after the start of `known`, in `function`, which is what
    /// became of it.
    pub fn same_call(
        &self,
        known: &Shape,
        function: FunctionRange,
        at: u32,
    ) -> Result<Rva, ScanError> {
        let there = known
            .same_place(&self.shape(function)?, at)
            .ok_or(ScanError::NotFound)?;
        self.call_target(Rva(function.start.0 + there))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(kinds: &[u16]) -> Shape {
        Shape {
            code: kinds.iter().map(|kind| (*kind, 2)).collect(),
            arguments: 1,
            layout: 2,
            size: 2 * kinds.len() as u32,
        }
    }

    #[test]
    fn what_may_differ() {
        let kinds: Vec<u16> = (0..100).collect();
        let known = shape(&kinds);
        let mut changed = kinds.clone();
        changed[50] = 500;
        changed.insert(20, 501);
        let changed = shape(&changed);
        assert!(known.accepts(&changed, Tolerance::SameLayout));
        assert!(!known.accepts(&known, Tolerance::Exact));
        let layout = Shape {
            layout: 3,
            ..changed.clone()
        };
        assert!(!known.accepts(&layout, Tolerance::SameLayout));
        assert!(known.accepts(&layout, Tolerance::SameArguments));
        let arguments = Shape {
            arguments: 3,
            ..changed
        };
        assert!(!known.accepts(&arguments, Tolerance::SameArguments));
        let other: Vec<u16> = (0..100).map(|n| if n % 5 == 0 { 500 } else { n }).collect();
        assert!(!known.accepts(&shape(&other), Tolerance::SameLayout));
        // Too short for a difference.
        let short = shape(&kinds[..30]);
        assert!(short.accepts(&short, Tolerance::SameLayout));
        assert!(!short.accepts(&shape(&kinds[..29]), Tolerance::SameLayout));
    }

    #[test]
    fn places_move_with_the_code_around_them() {
        let known = shape(&[1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let longer = shape(&[1, 90, 91, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(known.same_place(&longer, 8), Some(12));
        assert_eq!(known.same_place(&known, 8), Some(8));
        assert_eq!(known.same_place(&known, 7), None);
        assert_eq!(known.same_place(&known, 0), None);
        let near = shape(&[1, 2, 3, 90, 4, 5, 6, 7, 8, 9]);
        assert_eq!(known.same_place(&near, 8), None);
    }

    #[test]
    fn text_and_back() {
        let shape = shape(&[1, 0xffff, 3]);
        assert_eq!(Shape::parse(&shape.to_string()), Some(shape));
        for bad in ["", "1 2 3", "1 2 3 12345", "x 2 3 123456"] {
            assert_eq!(Shape::parse(bad), None, "{bad}");
        }
    }
}
