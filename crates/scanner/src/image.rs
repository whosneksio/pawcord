use std::fmt;
use std::ops::Range;

use windows::Win32::System::LibraryLoader::GetModuleHandleW;

/// An address counted from the start of the image, so it doesn't depend on where Windows loaded it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rva(pub u32);

impl fmt::Debug for Rva {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "+{:#x}", self.0)
    }
}

/// Which build of a program this is: a hash of its headers, which hold the linker's time stamp, sizes
/// and checksum.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BuildId(pub u64);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ImageError {
    #[error("not a PE64 image for x86-64")]
    NotPe64,
    #[error("the image is damaged: {0}")]
    Damaged(&'static str),
    #[error("Windows did not name the running program's image")]
    NoModule,
}

#[derive(Debug, Clone)]
pub struct Section {
    pub name: String,
    pub range: Range<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionRange {
    pub start: Rva,
    pub end: Rva,
}

impl FunctionRange {
    pub fn size(&self) -> u32 {
        self.end.0 - self.start.0
    }

    pub fn contains(&self, at: Rva) -> bool {
        (self.start..self.end).contains(&at)
    }
}

/// A `RUNTIME_FUNCTION` of the exception directory, which Windows wants sorted by `start`.
#[repr(C)]
#[derive(Clone, Copy)]
struct RuntimeFunction {
    start: u32,
    end: u32,
    unwind: u32,
}

const DIR_EXPORT: usize = 0;
const DIR_IMPORT: usize = 1;
const DIR_EXCEPTION: usize = 3;
const DIR_RELOCATION: usize = 5;

const UNW_FLAG_CHAININFO: u8 = 4;
/// `unwind` then holds the address of another `RUNTIME_FUNCTION`.
const INDIRECT: u32 = 1;

pub struct PeImage {
    base: *const u8,
    size: u32,
    sections: Vec<Section>,
    /// Start and size of each data directory.
    directories: Vec<(u32, u32)>,
    id: BuildId,
    /// Backs `base` for an image that was read from a file. `u64` for the alignment.
    _owned: Option<Vec<u64>>,
}

// SAFETY: the image stays mapped as long as `self`, and is only read through bounds-checked copies.
unsafe impl Send for PeImage {}
// SAFETY: as above.
unsafe impl Sync for PeImage {}

/// Numbers that any bytes are valid for.
pub trait Plain: Copy {}
impl Plain for u8 {}
impl Plain for u16 {}
impl Plain for u32 {}
impl Plain for u64 {}
impl Plain for i32 {}

struct Headers {
    size: u32,
    headers: u32,
    sections: Vec<(Section, Range<u32>)>,
    directories: Vec<(u32, u32)>,
    id: BuildId,
}

/// `read` returns `None` outside the image.
fn parse(read: impl Fn(u32, usize) -> Option<Vec<u8>>) -> Result<Headers, ImageError> {
    let u16_at = |at| {
        read(at, 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .ok_or(ImageError::NotPe64)
    };
    let u32_at = |at| {
        read(at, 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or(ImageError::NotPe64)
    };
    if u16_at(0)? != 0x5a4d {
        return Err(ImageError::NotPe64);
    }
    let nt = u32_at(0x3c)?;
    if nt > 0x800 || u32_at(nt)? != 0x4550 || u16_at(nt + 4)? != 0x8664 || u16_at(nt + 24)? != 0x20b
    {
        return Err(ImageError::NotPe64);
    }
    let optional = nt + 24;
    let count = u32_at(optional + 108)?.min(16);
    let directories = (0..count)
        .map(|i| {
            Ok((
                u32_at(optional + 112 + 8 * i)?,
                u32_at(optional + 116 + 8 * i)?,
            ))
        })
        .collect::<Result<_, ImageError>>()?;
    let table = optional + u32::from(u16_at(nt + 20)?);
    let sections = (0..u32::from(u16_at(nt + 6)?.min(96)))
        .map(|i| {
            let at = table + 40 * i;
            let name = read(at, 8).ok_or(ImageError::NotPe64)?;
            let name = String::from_utf8_lossy(&name)
                .trim_end_matches('\0')
                .to_owned();
            let (start, raw) = (u32_at(at + 12)?, u32_at(at + 20)?);
            let end = start.checked_add(u32_at(at + 8)?);
            let raw_end = raw.checked_add(u32_at(at + 16)?);
            let (Some(end), Some(raw_end)) = (end, raw_end) else {
                return Err(ImageError::Damaged("a section is too large"));
            };
            Ok((
                Section {
                    name,
                    range: start..end,
                },
                raw..raw_end,
            ))
        })
        .collect::<Result<_, ImageError>>()?;
    let mut id = 0xcbf2_9ce4_8422_2325u64;
    for (at, byte) in read(nt, 24 + 112)
        .ok_or(ImageError::NotPe64)?
        .into_iter()
        .enumerate()
    {
        // ImageBase: the loader writes the real one here.
        if !(48..56).contains(&at) {
            id = (id ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
    }
    Ok(Headers {
        size: u32_at(optional + 56)?,
        headers: u32_at(optional + 60)?,
        sections,
        directories,
        id: BuildId(id),
    })
}

impl PeImage {
    /// The program this process runs.
    pub fn current() -> Result<Self, ImageError> {
        // SAFETY: with no name, this only returns the address of the program's own image.
        let module = unsafe { GetModuleHandleW(None) }.map_err(|_| ImageError::NoModule)?;
        // SAFETY: that image was loaded by Windows and stays until the process ends.
        unsafe { Self::from_base(module.0.cast()) }
    }

    /// # Safety
    /// `base` must be an image that Windows loaded and that stays loaded as long as the value lives.
    pub unsafe fn from_base(base: *const u8) -> Result<Self, ImageError> {
        let headers = parse(|at, len| {
            // One page is mapped for the headers of any image, and Windows puts them all in there.
            if at as usize + len > 0x1000 {
                return None;
            }
            // SAFETY: inside the first page, which the caller vouches for.
            Some(unsafe { std::slice::from_raw_parts(base.add(at as usize), len) }.to_vec())
        })?;
        Self::assemble(base, headers, None)
    }

    /// Lays a file out in memory as Windows would, without relocating or binding it.
    pub fn from_file(file: &[u8]) -> Result<Self, ImageError> {
        let headers = parse(|at, len| Some(file.get(at as usize..at as usize + len)?.to_vec()))?;
        if headers.size > 0x6000_0000 {
            return Err(ImageError::Damaged("the image is too large"));
        }
        let mut memory = vec![0u64; (headers.size as usize).div_ceil(8)];
        // SAFETY: the vector's own memory, and any bytes are valid as `u8`.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(memory.as_mut_ptr().cast::<u8>(), headers.size as usize)
        };
        let whole = (
            Section {
                name: String::new(),
                range: 0..headers.headers,
            },
            0..headers.headers,
        );
        for (section, raw) in std::iter::once(&whole).chain(&headers.sections) {
            let len = raw.len().min(section.range.len());
            let from = file.get(raw.start as usize..raw.start as usize + len);
            let to =
                bytes.get_mut(section.range.start as usize..section.range.start as usize + len);
            match (from, to) {
                (Some(from), Some(to)) => to.copy_from_slice(from),
                _ => {
                    return Err(ImageError::Damaged(
                        "a section lies outside the file or image",
                    ));
                }
            }
        }
        Self::assemble(memory.as_ptr().cast(), headers, Some(memory))
    }

    fn assemble(
        base: *const u8,
        headers: Headers,
        owned: Option<Vec<u64>>,
    ) -> Result<Self, ImageError> {
        let sections: Vec<Section> = headers
            .sections
            .into_iter()
            .map(|(section, _)| section)
            .collect();
        if sections
            .iter()
            .any(|section| section.range.end > headers.size)
        {
            return Err(ImageError::Damaged("a section lies outside the image"));
        }
        let directories = headers.directories;
        let image = Self {
            base,
            size: headers.size,
            sections,
            directories,
            id: headers.id,
            _owned: owned,
        };
        for directory in [DIR_EXPORT, DIR_IMPORT, DIR_EXCEPTION] {
            let (start, size) = image.directory(directory);
            if start.checked_add(size).is_none_or(|end| end > image.size) {
                return Err(ImageError::Damaged("a directory lies outside the image"));
            }
        }
        if !image.directory(DIR_EXCEPTION).0.is_multiple_of(4) {
            return Err(ImageError::Damaged(
                "the exception directory is not aligned",
            ));
        }
        Ok(image)
    }

    pub fn build_id(&self) -> BuildId {
        self.id
    }

    pub fn base(&self) -> *const u8 {
        self.base
    }

    pub fn address(&self, at: Rva) -> *const u8 {
        self.base.wrapping_add(at.0 as usize)
    }

    pub fn section(&self, name: &str) -> Option<&Section> {
        self.sections.iter().find(|section| section.name == name)
    }

    fn directory(&self, index: usize) -> (u32, u32) {
        self.directories.get(index).copied().unwrap_or_default()
    }

    pub fn read<T: Plain>(&self, at: Rva) -> Option<T> {
        let end = at.0.checked_add(size_of::<T>() as u32)?;
        // SAFETY: inside the image, all of which Windows keeps mapped, and `T` takes any bytes.
        (end <= self.size).then(|| unsafe { self.address(at).cast::<T>().read_unaligned() })
    }

    /// Code or constants. Don't hold on to it while something in the range is patched.
    pub fn bytes(&self, range: Range<u32>) -> Option<&[u8]> {
        if range.start > range.end || range.end > self.size {
            return None;
        }
        // SAFETY: inside the mapped image, as in `read`.
        Some(unsafe { std::slice::from_raw_parts(self.address(Rva(range.start)), range.len()) })
    }

    /// The address that pointers inside the image count from. The loader updates it in the headers.
    pub fn pointer_base(&self) -> Option<u64> {
        let nt: u32 = self.read(Rva(0x3c))?;
        self.read(Rva(nt + 48))
    }

    fn text_at(&self, at: u32) -> Option<&str> {
        let limit = self.size.min(at.checked_add(512)?);
        let bytes = self.bytes(at..limit)?;
        std::str::from_utf8(&bytes[..bytes.iter().position(|&byte| byte == 0)?]).ok()
    }

    /// Where the address of an imported function is kept. `dll` as in the import table, in any case.
    pub fn import_slot(&self, dll: &str, symbol: &str) -> Option<Rva> {
        let (mut at, size) = self.directory(DIR_IMPORT);
        if size == 0 {
            return None;
        }
        loop {
            let names: u32 = self.read(Rva(at))?;
            let dll_name: u32 = self.read(Rva(at + 12))?;
            let slots: u32 = self.read(Rva(at + 16))?;
            if dll_name == 0 {
                return None;
            }
            // Without a table of its own for the names, they are gone once the addresses are in.
            if names != 0
                && self
                    .text_at(dll_name)
                    .is_some_and(|name| name.eq_ignore_ascii_case(dll))
            {
                for i in 0.. {
                    let entry: u64 = self.read(Rva(names + 8 * i))?;
                    if entry == 0 {
                        break;
                    }
                    let by_ordinal = entry >> 63 != 0;
                    if !by_ordinal && self.text_at(entry as u32 + 2) == Some(symbol) {
                        return Some(Rva(slots + 8 * i));
                    }
                }
            }
            at += 20;
        }
    }

    pub fn export(&self, symbol: &str) -> Option<Rva> {
        let (at, size) = self.directory(DIR_EXPORT);
        if size == 0 {
            return None;
        }
        let field = |offset| self.read::<u32>(Rva(at + offset));
        let (count, functions, names, ordinals) = (field(24)?, field(28)?, field(32)?, field(36)?);
        let index = (0..count).find(|i| {
            self.read(Rva(names + 4 * i))
                .is_some_and(|name| self.text_at(name) == Some(symbol))
        })?;
        let ordinal: u16 = self.read(Rva(ordinals + 2 * index))?;
        let function: u32 = self.read(Rva(functions + 4 * u32::from(ordinal)))?;
        // Inside the directory it would be the name of another DLL's function.
        (!(at..at + size).contains(&function)).then_some(Rva(function))
    }

    fn functions(&self) -> &[RuntimeFunction] {
        let (start, size) = self.directory(DIR_EXCEPTION);
        let count = size as usize / size_of::<RuntimeFunction>();
        // SAFETY: `assemble` checked that the table is inside the image and aligned.
        unsafe { std::slice::from_raw_parts(self.address(Rva(start)).cast(), count) }
    }

    pub fn function_count(&self) -> usize {
        self.functions().len()
    }

    /// The table's entries as they are. A function that the compiler split has several.
    pub fn fragments(&self) -> impl Iterator<Item = FunctionRange> + '_ {
        self.functions()
            .iter()
            .filter(|function| function.start < function.end && function.end <= self.size)
            .map(|function| FunctionRange {
                start: Rva(function.start),
                end: Rva(function.end),
            })
    }

    fn entry_at(&self, at: Rva) -> Option<RuntimeFunction> {
        let functions = self.functions();
        let after = functions.partition_point(|function| function.start <= at.0);
        let found = functions[after.checked_sub(1)?];
        (at.0 < found.end && found.end <= self.size).then_some(found)
    }

    /// The piece of code with unwind data of its own that `at` is in. `None` for a leaf function, which
    /// needs no entry.
    pub fn fragment_containing(&self, at: Rva) -> Option<FunctionRange> {
        let found = self.entry_at(at)?;
        Some(FunctionRange {
            start: Rva(found.start),
            end: Rva(found.end),
        })
    }

    /// The function `at` belongs to. From a split-off piece, this follows the unwind data back to the
    /// part with the function's entry.
    pub fn function_containing(&self, at: Rva) -> Option<FunctionRange> {
        let mut found = self.entry_at(at)?;
        for _ in 0..32 {
            found = match self.chained(found.unwind) {
                Some(parent) => parent?,
                None => {
                    return Some(FunctionRange {
                        start: Rva(found.start),
                        end: Rva(found.end),
                    });
                }
            };
        }
        None
    }

    /// `None`: this is the first part. `Some(None)`: the data is damaged.
    fn chained(&self, unwind: u32) -> Option<Option<RuntimeFunction>> {
        let parent = if unwind & INDIRECT != 0 {
            unwind & !INDIRECT
        } else {
            let flags: u8 = self.read(Rva(unwind))?;
            if flags >> 3 & UNW_FLAG_CHAININFO == 0 {
                return None;
            }
            let codes: u8 = self.read(Rva(unwind + 2))?;
            // Two bytes a code, padded to an even number of them.
            unwind + 4 + 2 * ((u32::from(codes) + 1) & !1)
        };
        let field = |offset| self.read::<u32>(Rva(parent.checked_add(offset)?));
        Some((|| {
            Some(RuntimeFunction {
                start: field(0)?,
                end: field(4)?,
                unwind: field(8)?,
            })
        })())
    }

    /// Where Windows adds the image's address to 8 bytes, in order. Their values differ at each start.
    pub fn relocations(&self, range: Range<u32>) -> Vec<u32> {
        let (mut at, size) = self.directory(DIR_RELOCATION);
        let end = at.saturating_add(size).min(self.size);
        let mut found = Vec::new();
        while at + 8 <= end {
            let (Some(page), Some(len)) =
                (self.read::<u32>(Rva(at)), self.read::<u32>(Rva(at + 4)))
            else {
                break;
            };
            if len < 8 {
                break;
            }
            if page < range.end && page.saturating_add(0x1000) > range.start {
                for entry in (at + 8..(at + len).min(end)).step_by(2) {
                    let entry = self.read::<u16>(Rva(entry)).unwrap_or(0);
                    let place = page + u32::from(entry & 0xfff);
                    // IMAGE_REL_BASED_DIR64
                    if entry >> 12 == 10 && range.contains(&place) {
                        found.push(place);
                    }
                }
            }
            at += len;
        }
        found.sort_unstable();
        found
    }
}
