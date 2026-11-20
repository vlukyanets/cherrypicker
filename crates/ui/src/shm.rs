//! Shared-memory buffers the window is drawn into (`wl_shm`, ARGB8888).
//!
//! Two buffers: one can be drawn while the compositor still reads the other.

use std::os::fd::AsFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use wayland_client::QueueHandle;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_shm::{self, WlShm};

use crate::shell::State;

const SLOTS: usize = 2;

/// User data of a `wl_buffer`: set while the compositor may read it.
pub type Busy = Arc<AtomicBool>;

pub struct Buffers {
    shm: WlShm,
    slots: Vec<Slot>,
}

pub struct Slot {
    buffer: WlBuffer,
    busy: Busy,
    mapping: Mapping,
    width: usize,
    height: usize,
}

impl Buffers {
    pub fn new(shm: WlShm) -> Buffers {
        Buffers { shm, slots: Vec::new() }
    }

    /// A free buffer of `width` × `height` pixels, made when there is none of that size;
    /// `None` while the compositor holds all of them (its release wakes the loop).
    pub fn acquire(
        &mut self,
        width: usize,
        height: usize,
        qh: &QueueHandle<State>,
    ) -> Option<&mut Slot> {
        // Buffers of another size are of no use any more; drop the idle ones.
        self.slots.retain(|slot| {
            let keep =
                (slot.width == width && slot.height == height) || slot.busy.load(Ordering::Acquire);
            if !keep {
                slot.buffer.destroy();
            }
            keep
        });
        if let Some(index) = self.slots.iter().position(|slot| {
            slot.width == width && slot.height == height && !slot.busy.load(Ordering::Acquire)
        }) {
            return self.slots.get_mut(index);
        }
        if self.slots.len() >= SLOTS {
            return None;
        }
        let slot = Slot::new(&self.shm, width, height, qh)?;
        self.slots.push(slot);
        self.slots.last_mut()
    }

    pub fn destroy(self) {
        for slot in self.slots {
            slot.buffer.destroy();
        }
    }
}

impl Slot {
    fn new(shm: &WlShm, width: usize, height: usize, qh: &QueueHandle<State>) -> Option<Slot> {
        let stride = width.checked_mul(4)?;
        let len = stride.checked_mul(height).filter(|&len| len > 0)?;
        let fd = rustix::fs::memfd_create("cherrypicker", rustix::fs::MemfdFlags::CLOEXEC).ok()?;
        rustix::fs::ftruncate(&fd, len as u64).ok()?;
        let mapping = Mapping::new(&fd, len)?;
        let pool = shm.create_pool(fd.as_fd(), i32::try_from(len).ok()?, qh, ());
        let busy = Busy::default();
        let buffer = pool.create_buffer(
            0,
            i32::try_from(width).ok()?,
            i32::try_from(height).ok()?,
            i32::try_from(stride).ok()?,
            wl_shm::Format::Argb8888,
            qh,
            busy.clone(),
        );
        // The buffer keeps what it needs of the pool alive on the compositor's side.
        pool.destroy();
        Some(Slot { buffer, busy, mapping, width, height })
    }

    /// The pixels, one `u32` per pixel as `0xAARRGGBB`, row after row.
    pub fn pixels(&mut self) -> &mut [u32] {
        self.mapping.as_mut_slice()
    }

    pub fn buffer(&self) -> &WlBuffer {
        &self.buffer
    }

    /// Marks the buffer as handed to the compositor, until it releases it.
    pub fn submit(&self) {
        self.busy.store(true, Ordering::Release);
    }
}

/// A shared read-write mapping of a memfd.
struct Mapping {
    pointer: *mut std::ffi::c_void,
    len: usize,
}

impl Mapping {
    fn new(fd: &impl AsFd, len: usize) -> Option<Mapping> {
        // SAFETY: maps `len` bytes of a memfd we just sized to `len`; nothing else
        // truncates it while mapped.
        let pointer = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                len,
                rustix::mm::ProtFlags::READ | rustix::mm::ProtFlags::WRITE,
                rustix::mm::MapFlags::SHARED,
                fd,
                0,
            )
        }
        .ok()?;
        Some(Mapping { pointer, len })
    }

    fn as_mut_slice(&mut self) -> &mut [u32] {
        // SAFETY: the mapping is `len` bytes, page aligned (so aligned for u32), and
        // only reachable through `&mut self`. The compositor reads it only while the
        // buffer is busy, and busy buffers are never handed out.
        unsafe { std::slice::from_raw_parts_mut(self.pointer.cast::<u32>(), self.len / 4) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly the region mapped in `new`, once.
        let _ = unsafe { rustix::mm::munmap(self.pointer, self.len) };
    }
}
