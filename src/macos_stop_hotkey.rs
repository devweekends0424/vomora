//! Opt-in Carbon registration for this one emergency chord, not a keyboard monitor.
use std::{
    ffi::{c_ulong, c_void},
    marker::PhantomData,
    ptr::{NonNull, null_mut},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

type Ref = *mut c_void;
const NOT_HANDLED: i32 = -9874;
const HOTKEY_BUSY: i32 = -9878; // eventHotKeyExistsErr (CarbonEventsCore.h)
const KEY_CLASS: u32 = u32::from_be_bytes(*b"keyb");
const PRESSED: u32 = 5;
const RELEASED: u32 = 6;
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
const HOTKEY_ID_TYPE: u32 = u32::from_be_bytes(*b"hkid");
const PHYSICAL_M: u32 = 0x2e;
const CONTROL_OPTION_SHIFT: u32 = (1 << 12) | (1 << 11) | (1 << 9);
const EXCLUSIVE: u32 = 1;
const ID: HotKeyId = HotKeyId {
    signature: u32::from_be_bytes(*b"VMST"),
    id: 1,
};

#[derive(Clone, Copy, Eq, PartialEq)]
#[repr(C)]
struct HotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventType {
    class: u32,
    kind: u32,
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> Ref;
    fn InstallEventHandler(
        target: Ref,
        handler: extern "C" fn(Ref, Ref, Ref) -> i32,
        len: c_ulong,
        events: *const EventType,
        context: Ref,
        out: *mut Ref,
    ) -> i32;
    fn RemoveEventHandler(handler: Ref) -> i32;
    fn RegisterEventHotKey(
        key: u32,
        modifiers: u32,
        id: HotKeyId,
        target: Ref,
        options: u32,
        out: *mut Ref,
    ) -> i32;
    fn UnregisterEventHotKey(hotkey: Ref) -> i32;
    fn GetEventKind(event: Ref) -> u32;
    fn GetEventParameter(
        event: Ref,
        name: u32,
        kind: u32,
        actual_type: *mut u32,
        len: c_ulong,
        actual_len: *mut c_ulong,
        out: Ref,
    ) -> i32;
}

#[derive(Default)]
struct Delivery {
    active: AtomicBool,
    held: AtomicBool,
    pending: AtomicBool,
}

impl Delivery {
    fn reset(&self, active: bool) {
        self.pending.store(false, Ordering::Release);
        self.held.store(false, Ordering::Release);
        self.active.store(active, Ordering::Release);
    }

    fn handle(&self, id: HotKeyId, kind: u32) -> bool {
        if id != ID || !self.active.load(Ordering::Acquire) {
            return false;
        }
        match kind {
            PRESSED => {
                if !self.held.swap(true, Ordering::AcqRel) {
                    self.pending.store(true, Ordering::Release);
                }
                true
            }
            RELEASED => {
                self.held.store(false, Ordering::Release);
                true
            }
            _ => false,
        }
    }

    fn take(&self) -> bool {
        self.pending.swap(false, Ordering::AcqRel)
    }
}

static DELIVERY: Delivery = Delivery {
    active: AtomicBool::new(false),
    held: AtomicBool::new(false),
    pending: AtomicBool::new(false),
};

extern "C" fn handle_hotkey(_: Ref, event: Ref, _: Ref) -> i32 {
    if event.is_null() || !DELIVERY.active.load(Ordering::Acquire) {
        return NOT_HANDLED;
    }
    let mut id = HotKeyId {
        signature: 0,
        id: 0,
    };
    let mut actual_len: c_ulong = 0;
    let len = size_of::<HotKeyId>() as c_ulong;
    // SAFETY: Carbon owns the live callback event. The output is an initialized,
    // writable two-u32 buffer and both lengths use the SDK's ByteCount type.
    let result = unsafe {
        GetEventParameter(
            event,
            DIRECT_OBJECT,
            HOTKEY_ID_TYPE,
            null_mut(),
            len,
            &mut actual_len,
            (&mut id as *mut HotKeyId).cast(),
        )
    };
    if result != 0 || actual_len != len {
        return NOT_HANDLED;
    }
    // SAFETY: event is still valid for this callback.
    let kind = unsafe { GetEventKind(event) };
    if DELIVERY.handle(id, kind) {
        0
    } else {
        NOT_HANDLED
    }
}

#[derive(Default)]
pub(crate) struct Session {
    hotkey: Option<NonNull<c_void>>,
    handler: Option<NonNull<c_void>>,
    // Carbon's event APIs are main-thread-only. Bevy stores this as NonSend.
    _main_thread: PhantomData<Rc<()>>,
}

pub(crate) enum RegistrationError {
    Contended,
    Other(i32),
    Unregister(i32),
}

impl Session {
    pub(crate) fn enable(&mut self) -> Result<(), RegistrationError> {
        if self.hotkey.is_some() {
            return Ok(());
        }
        // SAFETY: run only in the main-thread NonSend Bevy system and never
        // register at startup. The registration uses no borrowed callback data.
        let target = unsafe { GetApplicationEventTarget() };
        if target.is_null() {
            return Err(RegistrationError::Other(NOT_HANDLED));
        }
        if self.handler.is_none() {
            let events = [
                EventType {
                    class: KEY_CLASS,
                    kind: PRESSED,
                },
                EventType {
                    class: KEY_CLASS,
                    kind: RELEASED,
                },
            ];
            let mut handler = null_mut();
            let status = unsafe {
                InstallEventHandler(
                    target,
                    handle_hotkey,
                    events.len() as c_ulong,
                    events.as_ptr(),
                    null_mut(),
                    &mut handler,
                )
            };
            self.handler = (status == 0).then(|| NonNull::new(handler)).flatten();
            if self.handler.is_none() {
                return Err(RegistrationError::Other(status));
            }
        }
        let mut hotkey = null_mut();
        let status = unsafe {
            RegisterEventHotKey(
                PHYSICAL_M,
                CONTROL_OPTION_SHIFT,
                ID,
                target,
                EXCLUSIVE,
                &mut hotkey,
            )
        };
        if status != 0 {
            self.remove_handler();
            return Err(if status == HOTKEY_BUSY {
                RegistrationError::Contended
            } else {
                RegistrationError::Other(status)
            });
        }
        self.hotkey = NonNull::new(hotkey);
        if self.hotkey.is_none() {
            self.remove_handler();
            return Err(RegistrationError::Other(NOT_HANDLED));
        }
        DELIVERY.reset(true);
        Ok(())
    }

    pub(crate) fn disable(&mut self) -> Result<(), RegistrationError> {
        if let Some(hotkey) = self.hotkey {
            // SAFETY: this session owns a registered hotkey and runs on the main thread.
            let status = unsafe { UnregisterEventHotKey(hotkey.as_ptr()) };
            if status != 0 {
                return Err(RegistrationError::Unregister(status));
            }
            self.hotkey = None;
        }
        DELIVERY.reset(false);
        self.remove_handler();
        Ok(())
    }

    fn remove_handler(&mut self) {
        if let Some(handler) = self.handler {
            // SAFETY: handler is the ref returned by our InstallEventHandler.
            if unsafe { RemoveEventHandler(handler.as_ptr()) } == 0 {
                self.handler = None;
            }
        }
    }

    pub(crate) fn is_registered(&self) -> bool {
        self.hotkey.is_some()
    }

    pub(crate) fn take_pending(&self) -> bool {
        self.is_registered() && DELIVERY.take()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.disable();
        DELIVERY.reset(false);
        self.remove_handler();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_own_id_and_one_press_until_release() {
        let delivery = Delivery::default();
        assert!(!delivery.handle(ID, PRESSED));
        delivery.reset(true);
        assert!(!delivery.handle(
            HotKeyId {
                signature: 1,
                id: ID.id
            },
            PRESSED
        ));
        assert!(!delivery.handle(
            HotKeyId {
                signature: ID.signature,
                id: ID.id + 1
            },
            PRESSED
        ));
        assert!(!delivery.handle(ID, 4));
        assert!(!delivery.take());
        assert!(delivery.handle(ID, PRESSED));
        assert!(delivery.take());
        assert!(delivery.handle(ID, PRESSED));
        assert!(!delivery.take());
        assert!(delivery.handle(ID, RELEASED));
        assert!(delivery.handle(ID, PRESSED));
        assert!(delivery.take());
        delivery.reset(false);
        assert!(!delivery.handle(ID, PRESSED));
        assert!(!delivery.take());
    }

    #[test]
    fn off_discards_pending_event() {
        let delivery = Delivery::default();
        delivery.reset(true);
        assert!(delivery.handle(ID, PRESSED));
        delivery.reset(false);
        assert!(!delivery.take());
    }
}
