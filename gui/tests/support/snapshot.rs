//! Native WKWebView screenshots shared by the desktop verification harnesses.
use std::ffi::{CString, c_char, c_void};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use wry::{WebView, WebViewExtMacOS};

#[repr(C)]
struct BlockDescriptor {
    reserved: usize,
    size: usize,
}

#[repr(C)]
struct GlobalBlock {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    descriptor: *const BlockDescriptor,
}

unsafe impl Send for GlobalBlock {}
unsafe impl Sync for GlobalBlock {}
unsafe impl Send for BlockDescriptor {}
unsafe impl Sync for BlockDescriptor {}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
}

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

unsafe extern "C" {
    static _NSConcreteGlobalBlock: c_void;
}

static SNAPSHOT_TARGET: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
static SNAPSHOT_ERR: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static SNAPSHOT_DONE: AtomicBool = AtomicBool::new(false);

fn sel(name: &str) -> *mut c_void {
    let c = CString::new(name).unwrap();
    unsafe { sel_registerName(c.as_ptr()) }
}

fn cls(name: &str) -> *mut c_void {
    let c = CString::new(name).unwrap();
    unsafe { objc_getClass(c.as_ptr()) }
}

unsafe extern "C" fn snapshot_completion_cb(
    _block: *mut c_void,
    ns_image: *mut c_void,
    ns_error: *mut c_void,
) {
    let err_slot = SNAPSHOT_ERR.get_or_init(|| Mutex::new(None));
    let target_slot = SNAPSHOT_TARGET.get_or_init(|| Mutex::new(None));
    let out_path = target_slot.lock().unwrap().take();

    if !ns_error.is_null() || ns_image.is_null() {
        *err_slot.lock().unwrap() = Some("WKWebView snapshot returned error or nil image".into());
        SNAPSHOT_DONE.store(true, Ordering::Release);
        return;
    }

    let Some(path) = out_path else {
        *err_slot.lock().unwrap() = Some("Missing snapshot target path".into());
        SNAPSHOT_DONE.store(true, Ordering::Release);
        return;
    };

    unsafe {
        let msg0: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const c_void);
        let tiff = msg0(ns_image, sel("TIFFRepresentation"));
        if tiff.is_null() {
            *err_slot.lock().unwrap() = Some("TIFFRepresentation returned nil".into());
            SNAPSHOT_DONE.store(true, Ordering::Release);
            return;
        }

        let msg1: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const c_void);
        let rep = msg1(cls("NSBitmapImageRep"), sel("imageRepWithData:"), tiff);
        if rep.is_null() {
            *err_slot.lock().unwrap() = Some("imageRepWithData returned nil".into());
            SNAPSHOT_DONE.store(true, Ordering::Release);
            return;
        }

        // NSBitmapImageFileTypePNG == 4 on macOS AppKit
        let rep_png: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            usize,
            *mut c_void,
        ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const c_void);
        let png_data = rep_png(
            rep,
            sel("representationUsingType:properties:"),
            4usize,
            std::ptr::null_mut(),
        );
        if png_data.is_null() {
            *err_slot.lock().unwrap() = Some("representationUsingType:PNG returned nil".into());
            SNAPSHOT_DONE.store(true, Ordering::Release);
            return;
        }

        let get_bytes: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const u8 =
            std::mem::transmute(objc_msgSend as *const c_void);
        let get_len: unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize =
            std::mem::transmute(objc_msgSend as *const c_void);
        let ptr = get_bytes(png_data, sel("bytes"));
        let len = get_len(png_data, sel("length"));
        if ptr.is_null() || len < 8 {
            *err_slot.lock().unwrap() = Some("PNG bytes empty".into());
            SNAPSHOT_DONE.store(true, Ordering::Release);
            return;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(e) = fs::write(&path, slice) {
            *err_slot.lock().unwrap() = Some(format!("Failed writing PNG: {e}"));
        }
    }
    SNAPSHOT_DONE.store(true, Ordering::Release);
}

static SNAPSHOT_BLOCK_DESC: BlockDescriptor = BlockDescriptor {
    reserved: 0,
    size: std::mem::size_of::<GlobalBlock>(),
};

pub(super) fn trigger_webview_png_snapshot(webview: &WebView, out_path: PathBuf) {
    SNAPSHOT_DONE.store(false, Ordering::Release);
    *SNAPSHOT_ERR
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap() = None;
    *SNAPSHOT_TARGET
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap() = Some(out_path);

    // Static global block stored in a OnceLock wrapper or created on stack with BLOCK_IS_GLOBAL?
    // Global blocks must live in static storage so ObjC runtime never tries to copy them off stack.
    static BLOCK: OnceLock<GlobalBlock> = OnceLock::new();
    let block = BLOCK.get_or_init(|| GlobalBlock {
        isa: unsafe { &_NSConcreteGlobalBlock as *const c_void },
        flags: 1 << 28, // BLOCK_IS_GLOBAL
        reserved: 0,
        invoke: snapshot_completion_cb,
        descriptor: &SNAPSHOT_BLOCK_DESC,
    });

    unsafe {
        let wk = webview.webview();
        let wk_ptr = (&*wk as *const _) as *mut c_void;
        let take_snap: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *const c_void) =
            std::mem::transmute(objc_msgSend as *const c_void);
        take_snap(
            wk_ptr,
            sel("takeSnapshotWithConfiguration:completionHandler:"),
            std::ptr::null_mut(),
            block as *const GlobalBlock as *const c_void,
        );
    }
}

pub(super) fn take_snapshot_finished() -> Result<bool, String> {
    if !SNAPSHOT_DONE.load(Ordering::Acquire) {
        return Ok(false);
    }
    if let Some(err) = SNAPSHOT_ERR
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap()
        .take()
    {
        return Err(err);
    }
    Ok(true)
}

unsafe fn nsstring(s: &str) -> *mut c_void {
    let c = CString::new(s).unwrap();
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
    unsafe { f(cls("NSString"), sel("stringWithUTF8String:"), c.as_ptr()) }
}

pub(super) fn set_window_dark_mode(webview: &WebView, dark: bool) {
    unsafe {
        let name = if dark {
            "NSAppearanceNameDarkAqua"
        } else {
            "NSAppearanceNameAqua"
        };
        let ns_name = nsstring(name);
        let appearance_named: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *mut c_void,
        ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const c_void);
        let appearance = appearance_named(cls("NSAppearance"), sel("appearanceNamed:"), ns_name);
        assert!(
            !appearance.is_null(),
            "Failed to obtain NSAppearance {name}"
        );

        let set_app: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
            std::mem::transmute(objc_msgSend as *const c_void);
        let ns_win = webview.ns_window();
        let ns_win_ptr = (&*ns_win as *const _) as *mut c_void;
        set_app(ns_win_ptr, sel("setAppearance:"), appearance);

        let wk = webview.webview();
        let wk_ptr = (&*wk as *const _) as *mut c_void;
        set_app(wk_ptr, sel("setAppearance:"), appearance);
    }
}
