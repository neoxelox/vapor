//! A power assertion of IOKit (`IOPMLib.h`), of the type that stops the
//! idle sleep of the system and nothing else. The system drops it with the
//! process. `pmset -g assertions` lists it under its name.
#![allow(unsafe_code)]

use std::io;

use core_foundation::base::TCFType;
use core_foundation::string::{CFString, CFStringRef};

use super::{AwakeHold, KeepAwake};

/// `kIOPMAssertPreventUserIdleSystemSleep`.
const TYPE: &str = "PreventUserIdleSystemSleep";
/// What the system shows a person who asks why the Mac does not sleep.
const NAME: &str = "Vapor is syncing files";
/// `kIOPMAssertionLevelOn`.
const LEVEL_ON: u32 = 255;
/// `kIOReturnSuccess`.
const SUCCESS: i32 = 0;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(
        assertion_type: CFStringRef,
        level: u32,
        name: CFStringRef,
        id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeKeepAwake;

/// The number of an assertion that this value owns.
struct Assertion(u32);

impl Drop for Assertion {
    fn drop(&mut self) {
        // SAFETY: the number is of an assertion that `hold` made, and this
        // is the one release of it. The call takes no pointer.
        unsafe { IOPMAssertionRelease(self.0) };
    }
}

impl KeepAwake for NativeKeepAwake {
    fn hold(&self) -> io::Result<AwakeHold> {
        let (assertion_type, name) = (CFString::new(TYPE), CFString::new(NAME));
        let mut id = 0;
        // SAFETY: the two strings live for the call, which keeps what it
        // needs of them, and `id` is an integer of this frame that it fills.
        let status = unsafe {
            IOPMAssertionCreateWithName(
                assertion_type.as_concrete_TypeRef(),
                LEVEL_ON,
                name.as_concrete_TypeRef(),
                &mut id,
            )
        };
        if status == SUCCESS {
            Ok(Box::new(Assertion(id)))
        } else {
            Err(io::Error::other(format!(
                "IOPMAssertionCreateWithName gave the status {status:#x}"
            )))
        }
    }
}

/// What the system lists for this process, as `pmset -g assertions` reads
/// it.
#[cfg(test)]
pub(super) fn this_process_holds_the_device() -> bool {
    use core_foundation::array::{CFArray, CFArrayRef};
    use core_foundation::base::CFType;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::number::CFNumber;

    unsafe extern "C" {
        fn IOPMCopyAssertionsByProcess(assertions: *mut CFDictionaryRef) -> i32;
    }

    let mut list: CFDictionaryRef = std::ptr::null();
    // SAFETY: `list` is a pointer of this frame, which the call fills with a
    // dictionary that the caller owns.
    let status = unsafe { IOPMCopyAssertionsByProcess(&mut list) };
    assert_eq!(status, SUCCESS, "the list of the assertions");
    if list.is_null() {
        return false;
    }
    // SAFETY: `list` is a dictionary of numbers to arrays (`IOPMLib.h`), and
    // the wrapper releases it.
    let list: CFDictionary<CFNumber, CFArray> =
        unsafe { CFDictionary::wrap_under_create_rule(list) };
    let me = CFNumber::from(std::process::id() as i32);
    let Some(mine) = list.find(&me) else {
        return false;
    };
    // SAFETY: the array lives as long as `list`, and each entry of it is a
    // dictionary with strings as its keys.
    let mine: CFArray<CFDictionary<CFString, CFType>> =
        unsafe { CFArray::wrap_under_get_rule(mine.as_concrete_TypeRef() as CFArrayRef) };
    mine.iter().any(|assertion| {
        let text = |key: &'static str| {
            let value = assertion.find(CFString::from_static_string(key));
            value.and_then(|value| value.downcast::<CFString>())
        };
        text("AssertType").is_some_and(|value| value == TYPE)
            && text("AssertName").is_some_and(|value| value == NAME)
    })
}
