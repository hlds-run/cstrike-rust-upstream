//! Win32 and COM calls: the system mouse parameters client.dll sets itself (`SystemParametersInfoA`,
//! `SPI_GETMOUSE` / `SPI_SETMOUSE`), the foreground window, and the MOTD page's WebView2 lockdown;
//! and the plugins' libraries.

#![allow(unsafe_code)]

use std::path::Path;

/// What makes a plugin's file its plugin (`cstrike_engine::plugin!`).
type LoadPlugin = fn() -> Result<Box<dyn cs_plugin::Plugin>, String>;

/// Loads the library at `path`, for good, and gives the function that makes its plugin and where
/// the system has the library ([`library_of`]). The file has been checked
/// ([`cs_plugin_file::PluginFile`]) and the player lets it run.
pub fn load_plugin(path: &Path) -> Result<(LoadPlugin, usize), String> {
    let failed = |e: libloading::Error| match std::io::Error::last_os_error().raw_os_error() {
        // ERROR_PROC_NOT_FOUND: the engine's library has not what it asks for.
        Some(127) if cfg!(windows) => cs_plugin_file::Refusal::OtherBuild.to_string(),
        _ => std::error::Error::source(&e).map_or_else(|| e.to_string(), |s| s.to_string()),
    };
    // SAFETY: the code of a library the player lets run runs here as this program's own. It is
    // looked for in its own folder, the program's and the system's, not in the current one.
    #[cfg(windows)]
    let library = unsafe {
        use libloading::os::windows::{LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library};
        Library::load_with_flags(path, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS)
    }
    .map_err(failed)?;
    // SAFETY: as above; every name it asks for is looked up before any of it runs.
    #[cfg(not(windows))]
    let library = unsafe {
        use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};
        Library::open(Some(path), RTLD_NOW | RTLD_LOCAL)
    }
    .map_err(failed)?;
    // SAFETY: the name is `plugin!`'s, of this type; the file says it is made for this very build
    // of the engine, whose library it takes its types from.
    let load = unsafe { library.get::<LoadPlugin>(b"cstrike_plugin_load\0") }.map(|f| *f).map_err(|_| cs_plugin_file::Refusal::NotAPlugin.to_string())?;
    // Its code stays for as long as the program does.
    std::mem::forget(library);
    Ok((load, library_of(load as *const core::ffi::c_void).unwrap_or_default()))
}

/// The library or program with the code or data at `address`: where the system has it.
#[cfg(windows)]
pub fn library_of(address: *const core::ffi::c_void) -> Option<usize> {
    /// `GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS`, and `…_UNCHANGED_REFCOUNT`.
    const FLAGS: u32 = 4 | 2;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExW(flags: u32, address: *const core::ffi::c_void, module: *mut usize) -> i32;
    }
    let mut module = 0;
    // SAFETY: with these flags the address is only looked up, whatever it is, and the handle
    // written to `module` is not counted.
    let found = unsafe { GetModuleHandleExW(FLAGS, address, &mut module) } != 0;
    found.then_some(module)
}

#[cfg(not(windows))]
pub fn library_of(address: *const core::ffi::c_void) -> Option<usize> {
    /// `Dl_info`.
    #[repr(C)]
    struct Info {
        name: *const core::ffi::c_char,
        base: *const core::ffi::c_void,
        symbol: *const core::ffi::c_char,
        at: *const core::ffi::c_void,
    }
    unsafe extern "C" {
        fn dladdr(address: *const core::ffi::c_void, info: *mut Info) -> core::ffi::c_int;
    }
    let mut info = Info { name: std::ptr::null(), base: std::ptr::null(), symbol: std::ptr::null(), at: std::ptr::null() };
    // SAFETY: the address is only looked up, whatever it is; what is found is written to `info`.
    let found = unsafe { dladdr(address, &mut info) } != 0;
    found.then_some(info.base as usize)
}

/// `SPI_GETMOUSE`: the two acceleration thresholds and the acceleration level.
#[cfg(windows)]
pub fn mouse_params() -> Option<[i32; 3]> {
    let mut params = [0i32; 3];
    // SAFETY: SPI_GETMOUSE writes three ints through pvParam, which points to `params`.
    let ok = unsafe { SystemParametersInfoA(SPI_GETMOUSE, 0, params.as_mut_ptr().cast(), 0) };
    (ok != 0).then_some(params)
}

/// `SPI_SETMOUSE` with `fWinIni` 0: for the session only, not written to the user profile.
#[cfg(windows)]
pub fn set_mouse_params(params: [i32; 3]) -> bool {
    let mut params = params;
    // SAFETY: SPI_SETMOUSE reads three ints through pvParam, which points to `params`.
    unsafe { SystemParametersInfoA(SPI_SETMOUSE, 0, params.as_mut_ptr().cast(), 0) != 0 }
}

#[cfg(not(windows))]
pub fn mouse_params() -> Option<[i32; 3]> {
    None
}

#[cfg(not(windows))]
pub fn set_mouse_params(_params: [i32; 3]) -> bool {
    false
}

#[cfg(windows)]
const SPI_GETMOUSE: u32 = 3;
#[cfg(windows)]
const SPI_SETMOUSE: u32 = 4;

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn SystemParametersInfoA(action: u32, param: u32, pv_param: *mut core::ffi::c_void, win_ini: u32) -> i32;
    fn GetForegroundWindow() -> isize;
}

/// Whether `window` is the foreground window. Keyboard focus moving into a child (the MOTD
/// page) leaves it there; switching to another application does not.
#[cfg(windows)]
pub fn is_foreground(window: &winit::window::Window) -> bool {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = window.window_handle() else { return false };
    let RawWindowHandle::Win32(h) = handle.as_raw() else { return false };
    // SAFETY: GetForegroundWindow takes nothing and returns a window handle or null.
    unsafe { GetForegroundWindow() == h.hwnd.get() }
}

#[cfg(not(windows))]
pub fn is_foreground(_window: &winit::window::Window) -> bool {
    false
}

/// The MOTD page's WebView2 settings and handlers wry does not cover: no script bridge, nothing
/// dropped in from outside, external protocols (`steam://`, `ms-settings:`, …), login prompts
/// and certificate error pages cancelled, and frames navigating only where `allowed` lets them
/// (wry's handler sees the main frame).
#[cfg(windows)]
pub fn lock_down_webview(
    webview: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2,
    controller: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller,
    allowed: fn(&str) -> bool,
) -> windows_core::Result<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL, ICoreWebView2_10, ICoreWebView2_14, ICoreWebView2_18, ICoreWebView2Controller4,
    };
    use webview2_com::{
        BasicAuthenticationRequestedEventHandler, LaunchingExternalUriSchemeEventHandler, NavigationStartingEventHandler, ServerCertificateErrorDetectedEventHandler,
    };
    use windows_core::Interface;
    let mut token = 0i64;
    // SAFETY: calls on live WebView2 objects from the thread that created them; each handler
    // gets its event's arguments for the duration of the call, and the URI string it is handed
    // is taken (and freed) once.
    unsafe {
        let settings = webview.Settings()?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsWebMessageEnabled(false)?;
        controller.cast::<ICoreWebView2Controller4>()?.SetAllowExternalDrop(false)?;
        webview.cast::<ICoreWebView2_18>()?.add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| args.map_or(Ok(()), |a| a.SetCancel(true)))),
            &mut token,
        )?;
        webview.cast::<ICoreWebView2_10>()?.add_BasicAuthenticationRequested(
            &BasicAuthenticationRequestedEventHandler::create(Box::new(|_, args| args.map_or(Ok(()), |a| a.SetCancel(true)))),
            &mut token,
        )?;
        webview.cast::<ICoreWebView2_14>()?.add_ServerCertificateErrorDetected(
            &ServerCertificateErrorDetectedEventHandler::create(Box::new(|_, args| args.map_or(Ok(()), |a| a.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)))),
            &mut token,
        )?;
        webview.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut uri = windows_core::PWSTR::null();
                args.Uri(&mut uri)?;
                if allowed(&webview2_com::take_pwstr(uri)) { Ok(()) } else { args.SetCancel(true) }
            })),
            &mut token,
        )?;
    }
    Ok(())
}
