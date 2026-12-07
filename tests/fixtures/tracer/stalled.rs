use std::{ffi::{CStr, c_char}, fs, thread, time::Duration};

#[unsafe(no_mangle)]
pub unsafe extern "system" fn sr_trace(settings: *const c_char) -> u32 {
    // The injector supplies four terminated fields. The first names the readiness marker.
    let marker = unsafe { CStr::from_ptr(settings) }.to_str().unwrap();
    fs::write(marker, "ready").unwrap();
    thread::sleep(Duration::from_secs(30));
    1
}
