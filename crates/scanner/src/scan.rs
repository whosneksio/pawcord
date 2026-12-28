use std::time::Instant;

use iced_x86::{Decoder, DecoderOptions, Instruction, OpKind};

use crate::{FunctionRange, Pattern, PeImage, Rva};

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ScanError {
    #[error("not found")]
    NotFound,
    #[error("found in more than one place, first at {0:?} and {1:?}")]
    Ambiguous(Rva, Rva),
    #[error("the search took too long")]
    TimedOut,
    #[error("the image has no {0} section")]
    NoSection(&'static str),
    #[error("the address is outside the image")]
    Outside,
}

/// A function's size, and a hash of its code without the addresses in it. Those change with every
/// build, also where the function itself didn't.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint {
    pub size: u32,
    pub hash: u64,
}

/// An instruction that refers to an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Xref {
    pub instruction: Rva,
    pub function: FunctionRange,
}

pub struct Scanner<'a> {
    image: &'a PeImage,
    deadline: Option<Instant>,
}

impl<'a> Scanner<'a> {
    pub fn new(image: &'a PeImage) -> Self {
        Self {
            image,
            deadline: None,
        }
    }

    pub fn with_deadline(image: &'a PeImage, deadline: Instant) -> Self {
        Self {
            image,
            deadline: Some(deadline),
        }
    }

    pub fn image(&self) -> &'a PeImage {
        self.image
    }

    pub(crate) fn in_time(&self) -> Result<(), ScanError> {
        match self.deadline {
            Some(deadline) if Instant::now() > deadline => Err(ScanError::TimedOut),
            _ => Ok(()),
        }
    }

    fn section(&self, name: &'static str) -> Result<(u32, &'a [u8]), ScanError> {
        let section = self.image.section(name).ok_or(ScanError::NoSection(name))?;
        let bytes = self
            .image
            .bytes(section.range.clone())
            .ok_or(ScanError::NoSection(name))?;
        Ok((section.range.start, bytes))
    }

    /// The one place in `.text` that fits.
    pub fn find_pattern(&self, pattern: &Pattern) -> Result<Rva, ScanError> {
        let (start, code) = self.section(".text")?;
        only(pattern.matches(code).map(|at| Rva(start + at as u32)))
    }

    /// The one place in `.rdata` with this text. Rust's strings have no end mark and lie side by side,
    /// so take one that isn't part of another.
    pub fn find_string(&self, text: &str) -> Result<Rva, ScanError> {
        let (start, data) = self.section(".rdata")?;
        only(memchr::memmem::find_iter(data, text).map(|at| Rva(start + at as u32)))
    }

    /// The one function that uses this text, directly or through a constant holding its address.
    pub fn find_user_of_string(&self, text: &str) -> Result<FunctionRange, ScanError> {
        let place = self.find_string(text)?;
        let mut users = self.xrefs_to(place)?;
        let (start, data) = self.section(".rdata")?;
        let address = self.image.pointer_base().ok_or(ScanError::Outside)? + u64::from(place.0);
        for at in memchr::memmem::find_iter(data, &address.to_le_bytes()).filter(|at| at % 8 == 0) {
            users.extend(self.xrefs_to(Rva(start + at as u32))?);
        }
        let mut functions: Vec<FunctionRange> =
            users.into_iter().map(|user| user.function).collect();
        functions.sort_by_key(|function| function.start);
        functions.dedup();
        match functions[..] {
            [] => Err(ScanError::NotFound),
            [function] => Ok(function),
            [first, second, ..] => Err(ScanError::Ambiguous(first.start, second.start)),
        }
    }

    /// Every instruction in a known function that refers to `target`, by address or as a jump or call.
    pub fn xrefs_to(&self, target: Rva) -> Result<Vec<Xref>, ScanError> {
        let (start, code) = self.section(".text")?;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        let share = code.len().div_ceil(threads).max(1);
        // First by arithmetic alone: an address in code is the distance from the instruction's end,
        // which is at most 4 bytes of operand further on. Only the few places that fit are decoded.
        let search = |first: usize| -> Result<Vec<u32>, ScanError> {
            let end = (first + share + 3).min(code.len());
            let mut hits = Vec::new();
            for (n, block) in (first..end.saturating_sub(3)).step_by(1 << 20).enumerate() {
                if n % 4 == 0 {
                    self.in_time()?;
                }
                let bytes = &code[block..(block + (1 << 20) + 3).min(end)];
                for (i, field) in bytes.windows(4).enumerate() {
                    let distance = u32::from_le_bytes([field[0], field[1], field[2], field[3]]);
                    let field_end = start.wrapping_add((block + i + 4) as u32);
                    let operand = target.0.wrapping_sub(field_end).wrapping_sub(distance);
                    if operand <= 4 {
                        hits.push(start + (block + i) as u32);
                    }
                }
            }
            Ok(hits)
        };
        let parts: Vec<Result<Vec<u32>, ScanError>> = std::thread::scope(|scope| {
            let running: Vec<_> = (0..code.len())
                .step_by(share)
                .map(|first| scope.spawn(move || search(first)))
                .collect();
            running
                .into_iter()
                .map(|part| part.join().unwrap_or(Err(ScanError::NotFound)))
                .collect()
        });
        let mut found = Vec::new();
        for field in parts.into_iter().collect::<Result<Vec<_>, _>>()?.concat() {
            self.in_time()?;
            if let Some(xref) = self.confirm(target, Rva(field)) {
                found.push(xref);
            }
        }
        Ok(found)
    }

    /// Whether the 4 bytes at `field` really are the address in an instruction that leads to `target`.
    fn confirm(&self, target: Rva, field: Rva) -> Option<Xref> {
        let fragment = self.image.fragment_containing(field)?;
        let (mut decoder, mut instruction) = self.decoder(fragment)?;
        while decoder.can_decode() {
            decoder.decode_out(&mut instruction);
            if instruction.next_ip() <= u64::from(field.0) {
                continue;
            }
            let offsets = decoder.get_constant_offsets(&instruction);
            let at = instruction.ip() as u32;
            let leads = if offsets.has_displacement()
                && at + offsets.displacement_offset() as u32 == field.0
            {
                instruction.is_ip_rel_memory_operand()
                    && instruction.ip_rel_memory_address() == u64::from(target.0)
            } else {
                offsets.has_immediate()
                    && at + offsets.immediate_offset() as u32 == field.0
                    && is_near_branch(&instruction)
                    && instruction.near_branch_target() == u64::from(target.0)
            };
            let function = self.image.function_containing(field)?;
            return leads.then_some(Xref {
                instruction: Rva(at),
                function,
            });
        }
        None
    }

    fn decoder(&self, range: FunctionRange) -> Option<(Decoder<'a>, Instruction)> {
        let code = self.image.bytes(range.start.0..range.end.0)?;
        let start = u64::from(range.start.0);
        Some((
            Decoder::with_ip(64, code, start, DecoderOptions::NONE),
            Instruction::default(),
        ))
    }

    pub fn fingerprint(&self, range: FunctionRange) -> Result<Fingerprint, ScanError> {
        let code = self
            .image
            .bytes(range.start.0..range.end.0)
            .ok_or(ScanError::Outside)?;
        let (mut decoder, mut instruction) = self.decoder(range).ok_or(ScanError::Outside)?;
        let mut masked = code.to_vec();
        let mut mask = |at: usize, len: usize| {
            if let Some(field) = masked.get_mut(at..at + len) {
                field.fill(0);
            }
        };
        while decoder.can_decode() {
            decoder.decode_out(&mut instruction);
            let offsets = decoder.get_constant_offsets(&instruction);
            let at = instruction.ip() as usize - range.start.0 as usize;
            if offsets.has_displacement() && instruction.is_ip_rel_memory_operand() {
                mask(
                    at + offsets.displacement_offset(),
                    offsets.displacement_size(),
                );
            }
            // Short jumps stay inside the function, so they are part of what it does.
            if is_near_branch(&instruction) && offsets.immediate_size() == 4 {
                mask(at + offsets.immediate_offset(), 4);
            }
        }
        for place in self.image.relocations(range.start.0..range.end.0) {
            mask((place - range.start.0) as usize, 8);
        }
        let hash = masked.iter().fold(0xcbf2_9ce4_8422_2325, |h: u64, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3)
        });
        Ok(Fingerprint {
            size: range.size(),
            hash,
        })
    }

    /// Where the call instruction at `at` leads.
    pub fn call_target(&self, at: Rva) -> Result<Rva, ScanError> {
        let opcode: u8 = self.image.read(at).ok_or(ScanError::Outside)?;
        let distance: i32 = self.image.read(Rva(at.0 + 1)).ok_or(ScanError::Outside)?;
        if opcode != 0xe8 {
            return Err(ScanError::NotFound);
        }
        Ok(Rva((at.0 + 5).wrapping_add_signed(distance)))
    }

    /// The address that the `lea` with a 64-bit register at `at` loads.
    pub fn lea_target(&self, at: Rva) -> Result<Rva, ScanError> {
        let [prefix, opcode, operand]: [u8; 3] = self
            .image
            .bytes(at.0..at.0.saturating_add(3))
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(ScanError::Outside)?;
        let distance: i32 = self.image.read(Rva(at.0 + 3)).ok_or(ScanError::Outside)?;
        if prefix & 0xf8 != 0x48 || opcode != 0x8d || operand & 0xc7 != 5 {
            return Err(ScanError::NotFound);
        }
        Ok(Rva((at.0 + 7).wrapping_add_signed(distance)))
    }

    /// The one function with this fingerprint whose `lea`, `at` bytes after its start, loads this text.
    /// The compiler repeats generic functions for each type, and only the type's name tells them apart.
    pub fn find_fingerprint_with_text(
        &self,
        wanted: Fingerprint,
        at: u32,
        text: &str,
    ) -> Result<Rva, ScanError> {
        let mut hits = Vec::new();
        for (n, function) in self.image.fragments().enumerate() {
            if n % 4096 == 0 {
                self.in_time()?;
            }
            if function.size() != wanted.size {
                continue;
            }
            let loads = self
                .lea_target(Rva(function.start.0.saturating_add(at)))
                .ok()
                .and_then(|to| {
                    self.image
                        .bytes(to.0..to.0.saturating_add(text.len() as u32))
                });
            if loads == Some(text.as_bytes()) && self.fingerprint(function)? == wanted {
                hits.push(function.start);
            }
        }
        only(hits.into_iter())
    }

    /// The one function with this fingerprint.
    pub fn find_fingerprint(&self, wanted: Fingerprint) -> Result<Rva, ScanError> {
        let mut hits = Vec::new();
        // Its size rules out nearly all of them before any code is read.
        for (n, function) in self.image.fragments().enumerate() {
            if n % 4096 == 0 {
                self.in_time()?;
            }
            if function.size() == wanted.size && self.fingerprint(function)? == wanted {
                hits.push(function.start);
                if hits.len() == 2 {
                    break;
                }
            }
        }
        only(hits.into_iter())
    }
}

fn is_near_branch(instruction: &Instruction) -> bool {
    instruction.op_count() > 0 && instruction.op0_kind() == OpKind::NearBranch64
}

fn only(mut hits: impl Iterator<Item = Rva>) -> Result<Rva, ScanError> {
    let first = hits.next().ok_or(ScanError::NotFound)?;
    match hits.next() {
        Some(second) => Err(ScanError::Ambiguous(first, second)),
        None => Ok(first),
    }
}
