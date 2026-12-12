//! A compressed frame's bytes, and the blocks the encoder keeps the picture's frames in.
//!
//! The picture's frames are 30 to 500 KB, sixty a second, each kept half a minute. Given to
//! the heap one by one, they leave it holding room it does not give back, more the longer
//! the recorder runs (`docs/benchmarks.md`, The heap under frames of every size). So the
//! encoder copies them into blocks of address space of their own ([`Blocks`]), one for each
//! keyframe interval, which is what the replay buffer lets go of at a time: a block is
//! memory only as far as its frames fill it, and goes back to Windows whole with the last
//! of them.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};

/// The address space a block takes: only the pages its frames fill are memory. A keyframe
/// interval is a second, 12.5 MB at 100 Mbps; one longer than this goes on in another block.
const RESERVE: usize = 32 << 20;
/// A block is given memory a page at a time, as its frames reach it.
const PAGE: usize = 4096;

/// A compressed frame as it is kept and passed about: its bytes and nothing else, shared
/// with any file being written from it, so cloning one copies nothing. A file is given a
/// Media Foundation sample around them, made when it is written (`clip::stamped`); kept for
/// as long as a frame is, one measured about 0.4 KB a frame of sound more than the bytes
/// alone. The picture's are a stretch of a block ([`Blocks`]); everything else's are their
/// own.
#[derive(Clone)]
pub struct Bytes(Kept);

#[derive(Clone)]
enum Kept {
    Own(Arc<[u8]>),
    Block {
        block: Arc<Block>,
        at: usize,
        length: usize,
    },
}

impl Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match &self.0 {
            Kept::Own(bytes) => bytes,
            // The stretch was written before this frame was made, and is never written
            // again.
            Kept::Block { block, at, length } => unsafe {
                std::slice::from_raw_parts(block.base.add(*at), *length)
            },
        }
    }
}

impl From<&[u8]> for Bytes {
    fn from(bytes: &[u8]) -> Self {
        Self(Kept::Own(bytes.into()))
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self(Kept::Own(bytes.into()))
    }
}

impl FromIterator<u8> for Bytes {
    fn from_iter<I: IntoIterator<Item = u8>>(bytes: I) -> Self {
        Self(Kept::Own(bytes.into_iter().collect()))
    }
}

impl PartialEq for Bytes {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl Eq for Bytes {}

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bytes({} bytes)", self.len())
    }
}

/// Address space reserved for frames, released with the last frame that is in it.
struct Block {
    base: *mut u8,
}

// A block is written only by the one `Blocks` that made it, only where no frame is yet, and
// through a pointer, never a reference over the whole of it; each frame reads only its own
// stretch, written before the frame was made and handed on.
unsafe impl Send for Block {}
unsafe impl Sync for Block {}

impl Block {
    fn reserve() -> Option<Arc<Self>> {
        let base = unsafe { VirtualAlloc(None, RESERVE, MEM_RESERVE, PAGE_NOACCESS) };
        (!base.is_null()).then(|| Arc::new(Self { base: base.cast() }))
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        unsafe {
            let _ = VirtualFree(self.base.cast(), 0, MEM_RELEASE);
        }
    }
}

/// Where the encoder puts the picture's frames: each keyframe starts a block, and the
/// frames up to the next one follow it in the same block. Held by the one thread that
/// takes frames from the encoder. Where Windows will not give a block, or a page of one, a
/// frame is its own, as all frames were.
#[derive(Default)]
pub struct Blocks {
    block: Option<Arc<Block>>,
    /// How far frames fill the block, and how far it is memory.
    used: usize,
    committed: usize,
}

impl Blocks {
    /// A copy of `bytes`, the frame that comes after the last one given.
    pub fn copy(&mut self, bytes: &[u8], keyframe: bool) -> Bytes {
        if bytes.len() > RESERVE {
            return bytes.into();
        }
        if keyframe || self.block.is_none() || self.used + bytes.len() > RESERVE {
            self.block = Block::reserve();
            (self.used, self.committed) = (0, 0);
        }
        let Some(block) = &self.block else {
            return bytes.into();
        };
        let end = self.used + bytes.len();
        if end > self.committed {
            let to = end.next_multiple_of(PAGE);
            let given = unsafe {
                VirtualAlloc(
                    Some(block.base.add(self.committed).cast_const().cast()),
                    to - self.committed,
                    MEM_COMMIT,
                    PAGE_READWRITE,
                )
            };
            if given.is_null() {
                self.block = None;
                return bytes.into();
            }
            self.committed = to;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), block.base.add(self.used), bytes.len());
        }
        let frame = Bytes(Kept::Block {
            block: Arc::clone(block),
            at: self.used,
            length: bytes.len(),
        });
        self.used = end;
        frame
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use super::*;

    fn block_of(bytes: &Bytes) -> Weak<Block> {
        match &bytes.0 {
            Kept::Block { block, .. } => Arc::downgrade(block),
            Kept::Own(_) => panic!("a frame of its own, not in a block"),
        }
    }

    /// Frames of `size` bytes, each filled with its own number.
    fn frame(number: u8, size: usize) -> Vec<u8> {
        vec![number; size]
    }

    #[test]
    fn frames_read_back_whole_and_a_keyframe_starts_a_block() {
        let mut blocks = Blocks::default();
        let sizes = [5000, 300_000, 1, 4096, 0, 77_777, 500_000, 12];
        let kept: Vec<Bytes> = sizes
            .iter()
            .enumerate()
            .map(|(number, size)| blocks.copy(&frame(number as u8, *size), number % 4 == 0))
            .collect();
        for (number, (bytes, size)) in kept.iter().zip(sizes).enumerate() {
            assert_eq!(**bytes, *frame(number as u8, size), "frame {number}");
        }
        let block = |index: usize| block_of(&kept[index]);
        assert!(block(0).ptr_eq(&block(3)), "an interval shares a block");
        assert!(!block(3).ptr_eq(&block(4)), "a keyframe starts another");
        assert!(block(4).ptr_eq(&block(7)));
    }

    #[test]
    fn a_block_lasts_as_long_as_any_frame_in_it() {
        let mut blocks = Blocks::default();
        let first = blocks.copy(&frame(1, 100_000), true);
        let second = blocks.copy(&frame(2, 100_000), false);
        let block = block_of(&first);
        // The next keyframe leaves the block to its frames.
        let next = blocks.copy(&frame(3, 10), true);
        drop(first);
        assert!(block.upgrade().is_some(), "one frame still holds it");
        assert_eq!(*second, *frame(2, 100_000));
        drop(second);
        assert!(block.upgrade().is_none(), "the last frame lets it go");
        assert_eq!(*next, *frame(3, 10));
    }

    #[test]
    fn an_interval_past_a_block_goes_on_in_another() {
        let mut blocks = Blocks::default();
        let megabyte = 1 << 20;
        let kept: Vec<Bytes> = (0..33)
            .map(|number| blocks.copy(&frame(number, megabyte), number == 0))
            .collect();
        assert!(block_of(&kept[0]).ptr_eq(&block_of(&kept[31])));
        assert!(!block_of(&kept[31]).ptr_eq(&block_of(&kept[32])));
        assert_eq!(*kept[32], *frame(32, megabyte));
        // A frame no block could hold is its own.
        let huge = blocks.copy(&frame(9, RESERVE + 1), false);
        assert!(matches!(huge.0, Kept::Own(_)));
        assert_eq!(huge.len(), RESERVE + 1);
    }
}
