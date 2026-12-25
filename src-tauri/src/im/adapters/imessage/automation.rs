//! Ask macOS about the Messages “send” command without sending an Apple event.
use std::ffi::c_void;

// CoreServices/AE/AEDataModel.h uses two-byte packing, including on arm64.
#[repr(C, packed(2))]
struct AEDesc {
    kind: u32,
    data: *mut c_void,
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn AECreateDesc(kind: u32, data: *const c_void, size: isize, out: *mut AEDesc) -> i16;
    fn AEDisposeDesc(desc: *mut AEDesc) -> i16;
}

type DeterminePermission = unsafe extern "C" fn(*const AEDesc, u32, u32, u8) -> i32;

pub(super) fn messages_access(prompt: bool) -> i32 {
    // macOS 10.14 introduced this API. Keep the application loadable on older systems.
    let symbol = unsafe {
        libc::dlsym(
            libc::RTLD_DEFAULT,
            c"AEDeterminePermissionToAutomateTarget".as_ptr(),
        )
    };
    if symbol.is_null() {
        return -4; // unimpErr
    }
    // SAFETY: signature from CoreServices/AE/AppleEvents.h. The framework is linked above.
    with_target(prompt, unsafe {
        std::mem::transmute::<*mut c_void, DeterminePermission>(symbol)
    })
}

fn with_target(prompt: bool, determine: DeterminePermission) -> i32 {
    let bundle = b"com.apple.MobileSMS";
    let mut target = AEDesc {
        kind: 0,
        data: std::ptr::null_mut(),
    };
    // SAFETY: AECreateDesc copies the bundle bytes into a new descriptor. Keep it
    // alive for the synchronous permission check and dispose it exactly once.
    unsafe {
        let result = AECreateDesc(
            u32::from_be_bytes(*b"bund"),
            bundle.as_ptr().cast(),
            bundle.len() as isize,
            &mut target,
        );
        if result != 0 {
            return result.into();
        }
        let status = determine(
            &target,
            u32::from_be_bytes(*b"icht"),
            u32::from_be_bytes(*b"send"),
            u8::from(prompt),
        );
        AEDisposeDesc(&mut target);
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_real_messages_target_without_invoking_the_permission_api() {
        unsafe extern "C" fn inspect(desc: *const AEDesc, class: u32, id: u32, ask: u8) -> i32 {
            // Avoid unwinding across the C ABI. Return a sentinel on mismatch.
            if unsafe { (*desc).kind }.to_be_bytes() != *b"bund"
                || class.to_be_bytes() != *b"icht"
                || id.to_be_bytes() != *b"send"
            {
                return -1;
            }
            ask.into()
        }
        assert_eq!(with_target(false, inspect), 0);
        assert_eq!(with_target(true, inspect), 1);
    }
}
