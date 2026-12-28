#![cfg_attr(not(feature = "std"), no_std)]

#[cfg(feature = "std")]
include!(concat!(env!("OUT_DIR"), "/wasm_binary.rs"));

#[derive(codec::Encode, codec::Decode)]
pub struct Call {
    pub amount: u32,
}

#[cfg(not(feature = "std"))]
mod wasm {
    use core::alloc::{GlobalAlloc, Layout};

    #[no_mangle]
    pub extern "C" fn answer() -> u32 {
        41 + codec::Encode::encoded_size(&super::Call { amount: 1 }) as u32
    }

    struct Nothing;
    unsafe impl GlobalAlloc for Nothing {
        unsafe fn alloc(&self, _: Layout) -> *mut u8 {
            core::ptr::null_mut()
        }
        unsafe fn dealloc(&self, _: *mut u8, _: Layout) {}
    }
    #[global_allocator]
    static NOTHING: Nothing = Nothing;

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
        loop {}
    }
}
