//! WDF object contexts: one pointer to a Rust value, kept in the object's context
//! memory, as `WDF_DECLARE_CONTEXT_TYPE` does in C.
//!
//! WDF allocates the context with the object and fills it with zeros, so a null pointer
//! means "not set yet". Whoever sets it frees it in the object's destroy callback.

use core::ffi::c_void;

use wdk_sys::{
    _WDF_EXECUTION_LEVEL, _WDF_SYNCHRONIZATION_SCOPE, PFN_WDF_OBJECT_CONTEXT_DESTROY, ULONG,
    WDF_OBJECT_ATTRIBUTES, WDF_OBJECT_CONTEXT_TYPE_INFO, WDFOBJECT,
    call_unsafe_wdf_function_binding,
};

/// A context type: WDF's description of a context that holds one pointer.
#[repr(transparent)]
pub struct ContextType(WDF_OBJECT_CONTEXT_TYPE_INFO);

// SAFETY: WDF only reads the description, and its pointers lead to statics (its name
// and itself), which never change.
unsafe impl Sync for ContextType {}

impl ContextType {
    /// The description of a context named `name`; `this` is the static that holds it,
    /// whose address WDF uses as the type's identity (`UniqueType`).
    pub const fn new(name: &'static core::ffi::CStr, this: &'static Self) -> Self {
        Self(WDF_OBJECT_CONTEXT_TYPE_INFO {
            Size: size_of::<WDF_OBJECT_CONTEXT_TYPE_INFO>() as ULONG,
            ContextName: name.as_ptr(),
            ContextSize: size_of::<*mut c_void>(),
            UniqueType: &raw const this.0,
            EvtDriverGetUniqueContextType: None,
        })
    }

    /// Object attributes with this context (`WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE`),
    /// and `destroy` called when the object is destroyed.
    pub fn attributes(
        &'static self,
        destroy: PFN_WDF_OBJECT_CONTEXT_DESTROY,
    ) -> WDF_OBJECT_ATTRIBUTES {
        WDF_OBJECT_ATTRIBUTES {
            Size: size_of::<WDF_OBJECT_ATTRIBUTES>() as ULONG,
            EvtDestroyCallback: destroy,
            ExecutionLevel: _WDF_EXECUTION_LEVEL::WdfExecutionLevelInheritFromParent,
            SynchronizationScope:
                _WDF_SYNCHRONIZATION_SCOPE::WdfSynchronizationScopeInheritFromParent,
            ContextTypeInfo: self.0.UniqueType,
            ..WDF_OBJECT_ATTRIBUTES::default()
        }
    }

    /// The context's pointer on `object`, or null if `object` has no such context.
    ///
    /// # Safety
    ///
    /// `object` is a live WDF object.
    pub unsafe fn slot(&'static self, object: WDFOBJECT) -> *mut *mut c_void {
        // SAFETY: `object` is live (the caller vouches), and `self` describes a context
        // type; WDF gives null for an object without it.
        let context = unsafe {
            call_unsafe_wdf_function_binding!(
                WdfObjectGetTypedContextWorker,
                object,
                self.0.UniqueType,
            )
        };
        context.cast()
    }

    /// The pointer the context holds, or null if it is not set or `object` has no such
    /// context.
    ///
    /// # Safety
    ///
    /// `object` is a live WDF object, and nothing writes the context at the same time.
    pub unsafe fn get(&'static self, object: WDFOBJECT) -> *mut c_void {
        // SAFETY: as `slot`; the caller vouches for `object`.
        let slot = unsafe { self.slot(object) };
        if slot.is_null() {
            return core::ptr::null_mut();
        }
        // SAFETY: the context is one pointer, allocated and zeroed by WDF with the
        // object, and nobody writes it now (the caller vouches).
        unsafe { slot.read() }
    }

    /// Sets the pointer the context holds; `false` if `object` has no such context.
    ///
    /// # Safety
    ///
    /// `object` is a live WDF object, and nothing reads or writes the context at the
    /// same time.
    pub unsafe fn set(&'static self, object: WDFOBJECT, value: *mut c_void) -> bool {
        // SAFETY: as `slot`; the caller vouches for `object`.
        let slot = unsafe { self.slot(object) };
        if slot.is_null() {
            return false;
        }
        // SAFETY: the context is one pointer, allocated by WDF with the object, and
        // nothing else uses it now (the caller vouches).
        unsafe { slot.write(value) };
        true
    }
}
