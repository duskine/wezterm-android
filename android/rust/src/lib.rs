use jni::objects::{JClass, JObject};
use jni::sys::jobject;
use jni::JNIEnv;
use std::ffi::c_void;

static mut SURFACE: *mut c_void = std::ptr::null_mut();

extern "C" {
    fn ANativeWindow_fromSurface(env: *mut c_void, surface: jobject) -> *mut c_void;
    fn ANativeWindow_release(window: *mut c_void);
}

#[no_mangle]
pub extern "system" fn Java_org_wezterm_android_SurfaceHost_nativeInitSurface(
    env: JNIEnv,
    _class: JClass,
    surface: JObject,
) -> i32 {
    unsafe {
        let window = ANativeWindow_fromSurface(env.get_raw() as *mut c_void, surface.into_raw());
        SURFACE = window;
        if window.is_null() {
            1
        } else {
            0
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_org_wezterm_android_SurfaceHost_nativeReleaseSurface(
    _env: JNIEnv,
    _class: JClass,
) {
    unsafe {
        if !SURFACE.is_null() {
            ANativeWindow_release(SURFACE);
            SURFACE = std::ptr::null_mut();
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_org_wezterm_android_SurfaceHost_nativeResizeSurface(
    _env: JNIEnv,
    _class: JClass,
    _width: i32,
    _height: i32,
) -> i32 {
    0
}
