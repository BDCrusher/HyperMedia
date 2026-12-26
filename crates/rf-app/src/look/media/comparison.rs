//! Opt-in, local, serial comparisons. No observers or fixtures are loaded at
//! startup. Never open user media or close a process which was already running.
use super::{MediaApp, view::press_button};
use crate::theme::Palette;
use gpui_kit::{
    component::button::ButtonVariants,
    component::{Disableable, Selectable, Sizable, h_flex, v_flex},
    *,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, ClientToScreen, CreateCompatibleDC,
            CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC,
            SRCCOPY, SelectObject,
        },
        System::{
            Com::{
                CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                GetProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
                PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
            },
        },
        UI::{
            Shell::{
                AO_NONE, ApplicationActivationManager, IApplicationActivationManager, IShellItem,
                IShellItemArray, SEE_MASK_CLASSNAME, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC,
                SEE_MASK_NOCLOSEPROCESS, SHCreateItemFromParsingName,
                SHCreateShellItemArrayFromShellItem, SHELLEXECUTEINFOW, ShellExecuteExW,
            },
            WindowsAndMessaging::{
                EnumChildWindows, EnumWindows, GA_ROOT, GetAncestor, GetClassNameW, GetClientRect,
                GetForegroundWindow, GetSystemMetrics, GetWindowRect, GetWindowThreadProcessId,
                HWND_TOPMOST, IsIconic, IsWindowVisible, PostMessageW, SM_CXVIRTUALSCREEN,
                SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE,
                SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos, WM_CLOSE, WindowFromPoint,
            },
        },
    },
    core::{BOOL, PCWSTR, w},
};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
enum Kind {
    #[default]
    Video,
    Photo,
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Photo => "Photo",
        }
    }
    fn workload(self) -> &'static str {
        match self {
            Self::Video => "1080p60 HEVC Main 10, silent synthetic video",
            Self::Photo => "1920 × 1080 synthetic PNG",
        }
    }
}
#[derive(Clone)]
enum Launch {
    Ours,
    Exe(PathBuf),
    Packaged(&'static str),
}
#[derive(Clone)]
struct App {
    name: &'static str,
    process: &'static str,
    launch: Launch,
    video: bool,
    photo: bool,
}
impl App {
    fn supports(&self, k: Kind) -> bool {
        match k {
            Kind::Video => self.video,
            Kind::Photo => self.photo,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sample {
    app: String,
    kind: Kind,
    trial: usize,
    first_ms: Option<f64>,
    ram_mib: Option<f64>,
    error: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Report {
    date: String,
    version: String,
    machine: rf_win::bench::Machine,
    gpu: String,
    samples: Vec<Sample>,
    cancelled: bool,
}
#[derive(Clone, Debug)]
struct Summary {
    app: String,
    kind: Kind,
    valid: usize,
    total: usize,
    ms: Option<f64>,
    ram: Option<f64>,
}
fn median(mut v: Vec<f64>) -> Option<f64> {
    v.retain(|v| v.is_finite() && *v >= 0.);
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n == 0 {
        None
    } else if n % 2 == 1 {
        Some(v[n / 2])
    } else {
        Some((v[n / 2 - 1] + v[n / 2]) / 2.)
    }
}
impl Report {
    fn summaries(&self) -> Vec<Summary> {
        let mut rows = Vec::new();
        for s in &self.samples {
            if rows
                .iter()
                .any(|r: &Summary| r.app == s.app && r.kind == s.kind)
            {
                continue;
            }
            let group: Vec<_> = self
                .samples
                .iter()
                .filter(|v| v.app == s.app && v.kind == s.kind)
                .collect();
            let valid = group.iter().filter(|s| s.first_ms.is_some()).count();
            rows.push(Summary {
                app: s.app.clone(),
                kind: s.kind,
                valid,
                total: group.len(),
                ms: median(group.iter().filter_map(|s| s.first_ms).collect()),
                ram: median(group.iter().filter_map(|s| s.ram_mib).collect()),
            });
        }
        rows
    }
}
#[derive(Default)]
pub(super) struct Comparison {
    cancel: Option<Arc<AtomicBool>>,
    task: Option<Task<()>>,
    status: String,
    inventory: Option<(rf_win::bench::Machine, String, Vec<String>)>,
    discovering: bool,
    excluded: Vec<String>,
    race: Kind,
    replay: Option<Instant>,
    report: Option<Arc<Report>>,
}
impl Drop for Comparison {
    fn drop(&mut self) {
        if let Some(c) = &self.cancel {
            c.store(true, Ordering::Release)
        }
    }
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetPackagesByPackageFamily(
        name: *const u16,
        count: *mut u32,
        names: *mut *mut u16,
        buffer_length: *mut u32,
        buffer: *mut u16,
    ) -> i32;
}
fn package_installed(family: &str) -> bool {
    let name = wide(family.as_ref());
    let (mut count, mut len) = (0, 0);
    let status = unsafe {
        GetPackagesByPackageFamily(
            name.as_ptr(),
            &mut count,
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
        )
    };
    (status == 122 || status == 0) && count > 0
}
fn locate(process: &str, paths: &[&str]) -> Option<PathBuf> {
    for root in [
        windows_registry::CURRENT_USER,
        windows_registry::LOCAL_MACHINE,
    ] {
        if let Ok(k) = root.open(format!(
            r"Software\Microsoft\Windows\CurrentVersion\App Paths\{process}"
        )) {
            if let Ok(p) = k.get_string("") {
                let p = PathBuf::from(p.trim_matches('"'));
                if p.is_absolute()
                    && p.is_file()
                    && p.file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case(process))
                {
                    return Some(p);
                }
            }
        }
    }
    for root in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(dir) = std::env::var_os(root) {
            for p in paths {
                let path = PathBuf::from(&dir).join(p);
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    None
}
fn detect() -> Vec<App> {
    let mut a = vec![App {
        name: "HyperMedia",
        process: "",
        launch: Launch::Ours,
        video: true,
        photo: true,
    }];
    for (name, family, id, process, video, photo) in [
        (
            "Windows Media Player",
            "Microsoft.ZuneMusic_8wekyb3d8bbwe",
            "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic",
            "Microsoft.Media.Player.exe",
            true,
            false,
        ),
        (
            "Screenbox",
            "18496Starpine.Screenbox_rm8wvch11q4my",
            "18496Starpine.Screenbox_rm8wvch11q4my!App",
            "Screenbox.exe",
            true,
            false,
        ),
        (
            "Windows Photos",
            "Microsoft.Windows.Photos_8wekyb3d8bbwe",
            "Microsoft.Windows.Photos_8wekyb3d8bbwe!App",
            "Photos.exe",
            false,
            true,
        ),
        (
            "ImageGlass",
            "DuongDieuPhap.ImageGlass_dhvarhd5k2r8t",
            "DuongDieuPhap.ImageGlass_dhvarhd5k2r8t!IMAGEGLASS",
            "ImageGlass.exe",
            false,
            true,
        ),
    ] {
        if package_installed(family) {
            a.push(App {
                name,
                process,
                launch: Launch::Packaged(id),
                video,
                photo,
            })
        }
    }
    for (name, process, paths, video, photo) in [
        (
            "VLC",
            "vlc.exe",
            &[r"VideoLAN\VLC\vlc.exe", r"Programs\VideoLAN\VLC\vlc.exe"][..],
            true,
            false,
        ),
        (
            "ImageGlass",
            "ImageGlass.exe",
            &[
                r"ImageGlass\ImageGlass.exe",
                r"ImageGlass\bin\ImageGlass.exe",
                r"Programs\ImageGlass\ImageGlass.exe",
            ][..],
            false,
            true,
        ),
        (
            "IrfanView",
            "i_view64.exe",
            &[
                r"IrfanView\i_view64.exe",
                r"Programs\IrfanView\i_view64.exe",
            ][..],
            false,
            true,
        ),
        (
            "XnView MP",
            "xnviewmp.exe",
            &[
                r"XnViewMP\xnviewmp.exe",
                r"XnView MP\xnviewmp.exe",
                r"Programs\XnViewMP\xnviewmp.exe",
            ][..],
            false,
            true,
        ),
        (
            "MPC-HC",
            "mpc-hc64.exe",
            &[
                r"MPC-HC\mpc-hc64.exe",
                r"MPC-HC\mpc-hc.exe",
                r"K-Lite Codec Pack\MPC-HC64\mpc-hc64.exe",
            ][..],
            true,
            false,
        ),
        (
            "MPC-BE",
            "mpc-be64.exe",
            &[r"MPC-BE x64\mpc-be64.exe", r"MPC-BE\mpc-be64.exe"][..],
            true,
            false,
        ),
    ] {
        if a.iter().any(|x| x.name == name) {
            continue;
        }
        if let Some(exe) = locate(process, paths) {
            a.push(App {
                name,
                process,
                launch: Launch::Exe(exe),
                video,
                photo,
            })
        }
    }
    a
}
fn processes() -> Vec<(u32, String)> {
    unsafe {
        let Ok(s) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return vec![];
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut v = Vec::new();
        let mut more = Process32FirstW(s, &mut e).is_ok();
        while more {
            let n = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            v.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..n])));
            more = Process32NextW(s, &mut e).is_ok()
        }
        let _ = CloseHandle(s);
        v
    }
}
unsafe extern "system" fn child(h: HWND, l: LPARAM) -> BOOL {
    let pair = unsafe { &mut *(l.0 as *mut (u32, bool)) };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if pid == pair.0 {
        pair.1 = true;
        BOOL(0)
    } else {
        BOOL(1)
    }
}
fn owns_window(h: HWND, pid: u32) -> bool {
    if h.0.is_null() {
        return false;
    }
    let mut p = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
    if p == pid {
        return true;
    }
    let mut pair = (pid, false);
    unsafe {
        let _ = EnumChildWindows(Some(h), Some(child), LPARAM(&mut pair as *mut _ as isize));
    }
    pair.1
}
// A Store app may first register a cloaked CoreWindow and subsequently move
// that child outside the visible desktop while a frame host displays it.
// Select the actual visible top-level frame containing the test-owned PID;
// never move, activate or sample the hidden launch placeholder.
fn visible_window(h: HWND, pid: u32) -> bool {
    unsafe {
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() || !owns_window(h, pid) {
            return false;
        }
        let mut cloak = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&mut cloak as *mut u32).cast(), 4);
        if cloak != 0 {
            return false;
        }
        let mut r = RECT::default();
        let mut cr = RECT::default();
        if GetWindowRect(h, &mut r).is_err()
            || GetClientRect(h, &mut cr).is_err()
            || cr.right < 300
            || cr.bottom < 200
        {
            return false;
        }
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        r.right > vx && r.left < vx + vw && r.bottom > vy && r.top < vy + vh
    }
}
unsafe extern "system" fn win(h: HWND, l: LPARAM) -> BOOL {
    let choice = unsafe { &mut *(l.0 as *mut (u32, HWND, i32)) };
    if !visible_window(h, choice.0) {
        return BOOL(1);
    }
    let mut cname = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut cname) }.max(0) as usize;
    let class = String::from_utf16_lossy(&cname[..n.min(cname.len())]);
    let mut p = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
    let score = (if class == "ApplicationFrameWindow" {
        100
    } else {
        0
    }) + (if unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) } == h {
        50
    } else {
        0
    }) + (if p == choice.0 { 10 } else { 20 })
        - (if class == "Windows.UI.Core.CoreWindow" {
            30
        } else {
            0
        });
    if score > choice.2 {
        choice.1 = h;
        choice.2 = score
    }
    BOOL(1)
}
fn find(pid: u32) -> Option<HWND> {
    let mut choice = (pid, HWND::default(), i32::MIN);
    unsafe {
        let _ = EnumWindows(Some(win), LPARAM(&mut choice as *mut _ as isize));
    }
    (!choice.1.0.is_null()).then_some(choice.1)
}
// Only sample central pixels belonging to the verified foreground window.
// Never store the image or inspect the user's other windows.
fn picture(h: HWND, pid: u32, require_foreground: bool) -> Option<Vec<u32>> {
    unsafe {
        if (require_foreground && GetAncestor(GetForegroundWindow(), GA_ROOT) != h)
            || !visible_window(h, pid)
        {
            return None;
        }
        let mut r = RECT::default();
        GetClientRect(h, &mut r).ok()?;
        if r.right < 300 || r.bottom < 200 {
            return None;
        }
        let mut p = POINT::default();
        if !ClientToScreen(h, &mut p).as_bool() {
            return None;
        }
        let (x, y, ww, hh) = (
            p.x + r.right / 4,
            p.y + r.bottom * 28 / 100,
            r.right / 2,
            r.bottom * 40 / 100,
        );
        let (vx, vy) = (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        );
        if x < vx
            || y < vy
            || x + ww > vx + GetSystemMetrics(SM_CXVIRTUALSCREEN)
            || y + hh > vy + GetSystemMetrics(SM_CYVIRTUALSCREEN)
        {
            return None;
        }
        let visible = || {
            [
                (x + 2, y + 2),
                (x + ww - 2, y + 2),
                (x + 2, y + hh - 2),
                (x + ww - 2, y + hh - 2),
                (x + ww / 2, y + hh / 2),
            ]
            .into_iter()
            .all(|(x, y)| GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) == h)
        };
        if !visible() {
            return None;
        }
        let screen = GetDC(None);
        if screen.0.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(Some(screen));
        if dc.0.is_null() {
            let _ = ReleaseDC(None, screen);
            return None;
        }
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: ww,
                biHeight: -hh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = match CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(b) => b,
            Err(_) => {
                let _ = DeleteDC(dc);
                let _ = ReleaseDC(None, screen);
                return None;
            }
        };
        let prev = SelectObject(dc, bmp.into());
        let ok = BitBlt(dc, 0, 0, ww, hh, Some(screen), x, y, SRCCOPY).is_ok();
        let _ = GdiFlush();
        let mut v = Vec::with_capacity(63);
        let mut chroma = 0;
        let mut hues = 0u8;
        if ok && !bits.is_null() {
            let px = std::slice::from_raw_parts(bits as *const u32, (ww * hh) as usize);
            for j in 1..=7 {
                for i in 1..=9 {
                    let c = px[((hh * j / 8) * ww + ww * i / 10) as usize] & 0x00ff_ffff;
                    let a = [c & 255, (c >> 8) & 255, (c >> 16) & 255];
                    let hi = *a.iter().max().unwrap();
                    let lo = *a.iter().min().unwrap();
                    if hi - lo > 80 {
                        chroma += 1;
                        hues |= 1
                            << ((a[0] > lo + 60) as u8
                                + 2 * (a[1] > lo + 60) as u8
                                + 4 * (a[2] > lo + 60) as u8)
                    }
                    v.push(c)
                }
            }
        }
        let _ = SelectObject(dc, prev);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        let _ = ReleaseDC(None, screen);
        if (require_foreground && GetAncestor(GetForegroundWindow(), GA_ROOT) != h)
            || !visible()
            || !owns_window(h, pid)
            || chroma < 6
        {
            return None;
        }
        Some(v)
    }
}
// The photo fixture has six distinct colors; ensure a splash screen or an
// unrelated colorful picture cannot satisfy the test. Allow display profile
// rounding and resize interpolation at block edges.
fn photo_pattern(v: &[u32]) -> bool {
    let colors = [
        [235i32, 35, 55],
        [25, 180, 235],
        [45, 210, 90],
        [240, 180, 20],
        [175, 50, 235],
        [20, 205, 185],
    ];
    let mut count = 0;
    let mut seen = 0u8;
    for &c in v {
        let rgb = [
            ((c >> 16) & 255) as i32,
            ((c >> 8) & 255) as i32,
            (c & 255) as i32,
        ];
        for (i, p) in colors.iter().enumerate() {
            if (0..3).all(|j| (rgb[j] - p[j]).abs() <= 45) {
                count += 1;
                seen |= 1 << i;
                break;
            }
        }
    }
    count >= 16 && seen.count_ones() >= 3
}
// Current Windows Photos is a full-trust file/protocol viewer. Its registered
// .png OpenWith ProgID invokes the correct viewer (not the user's default app
// and not its empty gallery). Read the registration; never change associations.
fn launch_photos(path: &Path, id: &str) -> anyhow::Result<u32> {
    let classes = windows_registry::CLASSES_ROOT;
    let keys = classes.open(r".png\OpenWithProgids")?;
    let mut selected = None;
    for (name, _) in keys.values()? {
        if let Ok(k) = classes.open(format!(r"{name}\Application")) {
            if k.get_string("AppUserModelID").ok().as_deref() == Some(id) {
                selected = Some(name);
                break;
            }
        }
    }
    let progid =
        selected.ok_or_else(|| anyhow::anyhow!("No registered Windows Photos PNG handler"))?;
    let file = wide(path.as_os_str());
    let class = wide(std::ffi::OsStr::new(&progid));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_CLASSNAME
            | SEE_MASK_NOCLOSEPROCESS
            | SEE_MASK_NOASYNC
            | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        lpClass: PCWSTR(class.as_ptr()),
        nShow: 1,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info)?;
        anyhow::ensure!(
            !info.hProcess.is_invalid(),
            "Windows Photos did not return a new process"
        );
        let pid = GetProcessId(info.hProcess);
        let _ = CloseHandle(info.hProcess);
        anyhow::ensure!(pid != 0, "Windows Photos process unavailable");
        Ok(pid)
    }
}
// Track only a newly created Photos.exe child whose live parent is the
// test-owned Photos process, not other package/background processes.
fn photos_children(pid: u32, before: &[u32]) -> Vec<HANDLE> {
    unsafe {
        let Ok(s) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return vec![];
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut handles = vec![];
        let mut more = Process32FirstW(s, &mut e).is_ok();
        while more {
            let n = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            if e.th32ParentProcessID == pid
                && !before.contains(&e.th32ProcessID)
                && String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case("Photos.exe")
            {
                if let Ok(h) = OpenProcess(
                    PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    false,
                    e.th32ProcessID,
                ) {
                    handles.push(h)
                }
            }
            more = Process32NextW(s, &mut e).is_ok();
        }
        let _ = CloseHandle(s);
        handles
    }
}
fn launch_package(id: &str, path: &Path, kind: Kind) -> anyhow::Result<u32> {
    if kind == Kind::Photo && id.eq_ignore_ascii_case("Microsoft.Windows.Photos_8wekyb3d8bbwe!App")
    {
        return launch_photos(path, id);
    }
    unsafe {
        let p = wide(path.as_os_str());
        let id = wide(id.as_ref());
        let m: IApplicationActivationManager =
            CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
        if kind == Kind::Photo {
            let arg = wide(std::ffi::OsStr::new(&format!("\"{}\"", path.display())));
            return Ok(m.ActivateApplication(
                PCWSTR(id.as_ptr()),
                PCWSTR(arg.as_ptr()),
                AO_NONE,
            )?);
        }
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(p.as_ptr()), None)?;
        let arr: IShellItemArray = SHCreateShellItemArrayFromShellItem(&item)?;
        Ok(m.ActivateForFile(PCWSTR(id.as_ptr()), &arr, w!("open"))?)
    }
}
struct Owned {
    pid: u32,
    child: Option<Child>,
    window: Option<HWND>,
    package: Option<HANDLE>,
    photos_before: Option<Vec<u32>>,
}
impl Drop for Owned {
    fn drop(&mut self) {
        let photos = if let (Some(before), Some(handle)) = (&self.photos_before, self.package) {
            if unsafe { WaitForSingleObject(handle, 0).0 } == 258 {
                photos_children(self.pid, before)
            } else {
                vec![]
            }
        } else {
            vec![]
        };
        if let Some(h) = self.window.or_else(|| find(self.pid)) {
            if owns_window(h, self.pid) {
                unsafe {
                    let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
        // The held handle identifies only a newly activated, verified process.
        if let Some(c) = &mut self.child {
            let end = Instant::now() + Duration::from_millis(900);
            while Instant::now() < end {
                if c.try_wait().ok().flatten().is_some() {
                    return;
                }
                thread::sleep(Duration::from_millis(30))
            }
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(h) = self.package.take() {
            unsafe {
                if WaitForSingleObject(h, 1500).0 == 258 {
                    let _ = TerminateProcess(h, 0);
                    let _ = WaitForSingleObject(h, 1000);
                }
                let _ = CloseHandle(h);
            }
        }
        for h in photos {
            unsafe {
                if WaitForSingleObject(h, 500).0 == 258 {
                    let _ = TerminateProcess(h, 0);
                    let _ = WaitForSingleObject(h, 1000);
                }
                let _ = CloseHandle(h);
            }
        }
    }
}
fn fixture(dir: &Path, k: Kind) -> anyhow::Result<PathBuf> {
    let path = dir.join(match k {
        Kind::Video => "HyperMedia benchmark video.mp4",
        Kind::Photo => "HyperMedia benchmark photo.png",
    });
    match k {
        Kind::Video => std::fs::write(&path, include_bytes!("comparison_assets/video_hevc.mp4"))?,
        Kind::Photo => {
            let im = image::RgbImage::from_fn(1920, 1080, |x, y| {
                let colors = [
                    [235, 35, 55],
                    [25, 180, 235],
                    [45, 210, 90],
                    [240, 180, 20],
                    [175, 50, 235],
                    [20, 205, 185],
                ];
                image::Rgb(colors[((x / 160 + y / 135) % 6) as usize])
            });
            im.save(&path)?;
        }
    }
    Ok(path)
}
fn measure(
    a: &App,
    k: Kind,
    path: &Path,
    dir: &Path,
    cancel: &AtomicBool,
) -> anyhow::Result<(f64, f64)> {
    let before = processes();
    anyhow::ensure!(!before.is_empty(), "Cannot verify process ownership");
    let process = match &a.launch {
        Launch::Exe(exe) => exe
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(a.process),
        _ => a.process,
    };
    if !matches!(a.launch, Launch::Ours) {
        anyhow::ensure!(
            !before.iter().any(|(_, n)| n.eq_ignore_ascii_case(process)),
            "Already running; close it and retry"
        )
    }
    let t = Instant::now();
    let mut own = match &a.launch {
        Launch::Packaged(id) => {
            let pid = launch_package(id, path, k)?;
            anyhow::ensure!(
                !before.iter().any(|(p, _)| *p == pid),
                "Existing process; not measured"
            );
            let current = processes();
            anyhow::ensure!(
                current
                    .iter()
                    .any(|(p, n)| *p == pid && n.eq_ignore_ascii_case(process)),
                "Could not confirm new packaged player"
            );
            let handle = unsafe {
                OpenProcess(
                    PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    false,
                    pid,
                )
            }
            .ok();
            Owned {
                pid,
                child: None,
                window: None,
                package: handle,
                photos_before: (a.name == "Windows Photos")
                    .then(|| before.iter().map(|(id, _)| *id).collect()),
            }
        }
        Launch::Exe(exe) => {
            let mut c = Command::new(exe);
            if a.name == "VLC" {
                c.args([
                    "--ignore-config",
                    "--no-one-instance",
                    "--no-playlist-enqueue",
                    "--no-qt-privacy-ask",
                    "--no-media-library",
                    "--no-metadata-network-access",
                    "--no-video-title-show",
                    "--no-qt-video-autoresize",
                    "--avcodec-hw=any",
                ]);
            }
            c.arg(path);
            let child = c.spawn()?;
            Owned {
                pid: child.id(),
                child: Some(child),
                window: None,
                package: None,
                photos_before: None,
            }
        }
        Launch::Ours => {
            let profile = dir.join(format!(
                "profile-{}",
                chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
            ));
            std::fs::create_dir_all(&profile)?;
            let lib = profile.join("library");
            std::fs::create_dir_all(&lib)?;
            let mut c = Command::new(std::env::current_exe()?);
            c.args(["--media", "--standalone"])
                .arg(path)
                .env("HYPERMEDIA_PROFILE", &profile)
                .env("RUSTYFILES_CONFIG_DIR", &profile)
                .env("RUSTYFILES_INSTANCE", profile.to_string_lossy().as_ref())
                .env(
                    "RUSTYFILES_LOOK_INSTANCE",
                    profile.to_string_lossy().as_ref(),
                )
                .env("DIRECTLOOK_MEDIA_TEST_LIBRARY", lib)
                .env("RUSTYFILES_MUTE", "1")
                .env("RUSTYFILES_DIALOG_OFF", "1")
                .env("RUSTYFILES_NO_INDEX", "1")
                .env("RUSTYFILES_RENDERER", "gpu");
            for (key, _) in std::env::vars_os() {
                let key_s = key.to_string_lossy();
                if key_s.starts_with("HYPERMEDIA_TEST_")
                    || key_s == "RUSTYFILES_LOOK"
                    || key_s == "HYPERMEDIA_MODE"
                    || key_s == "DIRECTLOOK_MEDIA_REFERENCE_STYLE"
                {
                    c.env_remove(key);
                }
            }
            let child = c.spawn()?;
            Owned {
                pid: child.id(),
                child: Some(child),
                window: None,
                package: None,
                photos_before: None,
            }
        }
    };
    let require_foreground = a.name != "Windows Photos";
    let mut first = None;
    let mut first_ms = 0.;
    let mut verified = false;
    while t.elapsed() < Duration::from_secs(8) {
        anyhow::ensure!(!cancel.load(Ordering::Acquire), "Cancelled");
        if own.window.is_some_and(|h| !visible_window(h, own.pid)) {
            own.window = None;
            first = None;
        }
        if own.window.is_none() {
            own.window = find(own.pid);
            if let Some(h) = own.window {
                unsafe {
                    let _ = SetWindowPos(
                        h,
                        Some(HWND_TOPMOST),
                        24,
                        24,
                        1247,
                        721,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    if require_foreground {
                        let _ = SetForegroundWindow(h);
                    }
                }
            }
        }
        if let Some(h) = own.window {
            if require_foreground && unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) } != h {
                unsafe {
                    if require_foreground {
                        let _ = SetForegroundWindow(h);
                    }
                }
            }
            if let Some(v) = picture(h, own.pid, require_foreground)
                .filter(|v| k != Kind::Photo || photo_pattern(v))
            {
                if let Some(p) = &first {
                    if k == Kind::Photo || p != &v {
                        verified = true;
                        break;
                    }
                } else {
                    first_ms = t.elapsed().as_secs_f64() * 1000.;
                    first = Some(v)
                }
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    anyhow::ensure!(verified, "Visible picture could not be verified");
    // Same post-open sampling window: median of five resident RAM samples.
    let mut ram = Vec::new();
    for _ in 0..5 {
        anyhow::ensure!(!cancel.load(Ordering::Acquire), "Cancelled");
        thread::sleep(Duration::from_millis(300));
        if let Some((ws, _, _)) = rf_win::bench::process_memory(own.pid) {
            ram.push(ws as f64 / 1_048_576.)
        }
    }
    Ok((
        first_ms,
        median(ram).ok_or_else(|| anyhow::anyhow!("RAM unavailable"))?,
    ))
}
fn gpu() -> String {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return "GPU unavailable".into();
        };
        let Ok(a) = f.EnumAdapters1(0) else {
            return "GPU unavailable".into();
        };
        let Ok(d) = a.GetDesc1() else {
            return "GPU unavailable".into();
        };
        let n = d
            .Description
            .iter()
            .position(|&x| x == 0)
            .unwrap_or(d.Description.len());
        String::from_utf16_lossy(&d.Description[..n])
    }
}
fn run(
    cancel: Arc<AtomicBool>,
    video: bool,
    photo: bool,
    excluded: Vec<String>,
    progress: impl Fn(String),
) -> anyhow::Result<Report> {
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    anyhow::ensure!(init.is_ok(), "COM unavailable");
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    let _com = Com;
    let root = std::env::temp_dir().join(format!(
        "HyperMedia-bench-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_millis()
    ));
    std::fs::create_dir(&root)?;
    struct Scratch(PathBuf, PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            if let Ok(p) = self.0.canonicalize() {
                if p.parent() == Some(self.1.as_path())
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("HyperMedia-bench-"))
                {
                    let _ = std::fs::remove_dir_all(&self.0);
                }
            }
        }
    }
    let _scratch = Scratch(root.clone(), std::env::temp_dir().canonicalize()?);
    let mut report = Report {
        date: chrono::Local::now().format("%Y-%m-%d").to_string(),
        version: env!("CARGO_PKG_VERSION").into(),
        machine: rf_win::bench::machine(&root),
        gpu: gpu(),
        samples: Vec::new(),
        cancelled: false,
    };
    let apps: Vec<_> = detect()
        .into_iter()
        .filter(|a| !excluded.iter().any(|n| n == a.name))
        .collect();
    for k in [Kind::Video, Kind::Photo] {
        if (k == Kind::Video && !video) || (k == Kind::Photo && !photo) {
            continue;
        }
        let p = fixture(&root, k)?;
        let list: Vec<_> = apps.iter().filter(|a| a.supports(k)).collect();
        for trial in 0..3 {
            for j in 0..list.len() {
                if cancel.load(Ordering::Acquire) {
                    report.cancelled = true;
                    return Ok(report);
                }
                let app = list[(j + trial) % list.len()];
                progress(format!("{} · {} · run {}/3", k.name(), app.name, trial + 1));
                let result = measure(app, k, &p, &root, &cancel);
                let (first_ms, ram_mib, error) = match result {
                    Ok((t, r)) => (Some(t), Some(r), None),
                    Err(e) => (None, None, Some(e.to_string())),
                };
                report.samples.push(Sample {
                    app: app.name.into(),
                    kind: k,
                    trial: trial + 1,
                    first_ms,
                    ram_mib,
                    error,
                });
            }
        }
    }
    Ok(report)
}
fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
fn fmt_ms(v: Option<f64>) -> String {
    v.map(|v| format!("{:.2} s", v / 1000.))
        .unwrap_or("Unavailable".into())
}
fn fmt_ram(v: Option<f64>) -> String {
    v.map(|v| format!("{v:.0} MiB"))
        .unwrap_or("Unavailable".into())
}
fn card_svg(r: &Report) -> String {
    use std::fmt::Write;
    let rows = r.summaries();
    let h = 265 + rows.len() * 78 + 106;
    let group = if rows.iter().any(|x| x.kind == Kind::Video) {
        Kind::Video
    } else {
        Kind::Photo
    };
    let valid: Vec<_> = rows
        .iter()
        .filter(|x| x.kind == group && x.valid >= 2 && x.ms.is_some())
        .collect();
    let headline = if valid.len() >= 2
        && valid.len() == rows.iter().filter(|x| x.kind == group).count()
        && !r.cancelled
    {
        let best = valid
            .iter()
            .min_by(|a, b| a.ms.unwrap().total_cmp(&b.ms.unwrap()))
            .unwrap();
        format!(
            "Fastest measured {}: {} · {}",
            group.name().to_lowercase(),
            best.app,
            fmt_ms(best.ms)
        )
    } else {
        "Media startup & memory".into()
    };
    let mut s = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="{h}"><defs><radialGradient id="glow" cx="100%" cy="0%" r="100%"><stop stop-color="#502508"/><stop offset="1" stop-color="#08080a"/></radialGradient></defs><rect width="1200" height="{h}" fill="url(#glow)"/><g font-family="Segoe UI, sans-serif"><text x="48" y="58" fill="#ff873e" font-size="32" font-weight="700">HyperMedia</text><text x="1152" y="54" fill="#b5b1b6" font-size="20" text-anchor="end">Speed test on my PC · {}</text><text x="48" y="101" fill="#b5b1b6" font-size="20">{}</text><text x="48" y="131" fill="#b5b1b6" font-size="18">{}</text><text x="48" y="193" fill="#fff" font-size="42" font-weight="700">{}</text><text x="48" y="226" fill="#a9a6ab" font-size="19">Time to visible picture</text><text x="674" y="226" fill="#a9a6ab" font-size="19">Resident RAM · lower is better</text>"##,
        esc(&r.date),
        esc(&format!(
            "{} · {} GB RAM · {}",
            r.machine.cpu, r.machine.ram_gb, r.machine.windows
        )),
        esc(&format!(
            "{} · {} · HyperMedia {}",
            r.gpu, r.machine.disk, r.version
        )),
        esc(&headline)
    );
    for (i, row) in rows.iter().enumerate() {
        let y = 270 + i * 78;
        let denom = rows
            .iter()
            .filter(|x| x.kind == row.kind)
            .filter_map(|x| x.ms)
            .fold(1., f64::max);
        let max_ram = rows
            .iter()
            .filter(|x| x.kind == row.kind)
            .filter_map(|x| x.ram)
            .fold(1., f64::max);
        let w = row.ms.map_or(0., |v| v / denom * 570.);
        let rw = row.ram.map_or(0., |v| v / max_ram * 478.);
        let c = if row.app == "HyperMedia" {
            "#ff873e"
        } else {
            "#92909a"
        };
        let _ = write!(
            s,
            r##"<text x="48" y="{y}" fill="#eee" font-size="21">{} · {}</text><text x="618" y="{y}" fill="#eee" font-size="20" text-anchor="end">{}</text><text x="1152" y="{y}" fill="#eee" font-size="20" text-anchor="end">{}</text><rect x="48" y="{}" width="570" height="12" rx="6" fill="#323137"/><rect x="48" y="{}" width="{w:.1}" height="12" rx="6" fill="{c}"/><rect x="674" y="{}" width="478" height="12" rx="6" fill="#323137"/><rect x="674" y="{}" width="{rw:.1}" height="12" rx="6" fill="{c}"/><text x="48" y="{}" fill="#9d999f" font-size="14">{}/{} verified runs</text>"##,
            row.kind.name(),
            esc(&row.app),
            fmt_ms(row.ms),
            fmt_ram(row.ram),
            y + 13,
            y + 13,
            y + 13,
            y + 13,
            y + 45,
            row.valid,
            row.total
        );
    }
    let _ = write!(
        s,
        r##"<text x="48" y="{}" fill="#a9a6ab" font-size="17">1080p60 HEVC Main 10 video / synthetic PNG · local repeated tests · unverified runs excluded · one process per app</text><text x="48" y="{}" fill="#ff873e" font-size="18">github.com/BDCrusher/HyperMedia</text></g></svg>"##,
        h - 54,
        h - 25
    );
    s
}
impl MediaApp {
    fn comparison_start(&mut self, video: bool, photo: bool, cx: &mut Context<Self>) {
        if self.comparison.cancel.is_some() {
            return;
        }
        if self.status(cx).playing {
            self.comparison.status = "Pause playback before benchmarking.".into();
            cx.notify();
            return;
        }
        // Benchmarking launches independent player windows; the main app stays paused.
        let cancel = Arc::new(AtomicBool::new(false));
        let token = cancel.clone();
        self.comparison.cancel = Some(cancel);
        self.comparison.report = None;
        self.comparison.status = "Preparing local fixtures…".into();
        let (tx, mut rx) =
            futures::channel::mpsc::unbounded::<Result<String, anyhow::Result<Report>>>();
        let progress = tx.clone();
        let excluded = self.comparison.excluded.clone();
        let report_path =
            crate::look::media_mode::state_dir().map(|p| p.join("comparison-results.json"));
        thread::spawn(move || {
            let r = run(token, video, photo, excluded, |s| {
                let _ = progress.unbounded_send(Ok(s));
            });
            if let (Ok(report), Some(path)) = (&r, report_path) {
                if !report.cancelled {
                    if let Ok(data) = serde_json::to_vec_pretty(report) {
                        let _ = std::fs::write(path, data);
                    }
                }
            }
            let _ = tx.unbounded_send(Err(r));
        });
        self.comparison.task = Some(cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while let Some(event) = rx.next().await {
                let done = event.is_err();
                if this
                    .update(cx, |app, cx| {
                        match event {
                            Ok(s) => app.comparison.status = s,
                            Err(Ok(r)) => {
                                app.comparison.status = if r.cancelled {
                                    "Cancelled (partial measurements)"
                                } else {
                                    "Finished"
                                }
                                .into();
                                app.comparison.race =
                                    if r.samples.iter().any(|s| s.kind == Kind::Video) {
                                        Kind::Video
                                    } else {
                                        Kind::Photo
                                    };
                                app.comparison.report = Some(Arc::new(r));
                                app.comparison.cancel = None;
                            }
                            Err(Err(e)) => {
                                app.comparison.status = e.to_string();
                                app.comparison.cancel = None;
                            }
                        }
                        cx.notify()
                    })
                    .is_err()
                    || done
                {
                    break;
                }
            }
        }));
        cx.notify();
    }
    pub(super) fn comparison_prepare(&mut self, cx: &mut Context<Self>) {
        if self.comparison.discovering || self.comparison.inventory.is_some() {
            return;
        }
        self.comparison.discovering = true;
        let previous =
            crate::look::media_mode::state_dir().map(|p| p.join("comparison-results.json"));
        cx.spawn(async move |this, cx| {
            let data = cx
                .background_executor()
                .spawn(async move {
                    let names = detect().iter().map(|a| a.name.to_owned()).collect();
                    (
                        rf_win::bench::machine(&std::env::temp_dir()),
                        gpu(),
                        names,
                        previous
                            .and_then(|p| std::fs::read(p).ok())
                            .and_then(|v| serde_json::from_slice::<Report>(&v).ok()),
                    )
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                let (machine, gpu, names, report) = data;
                app.comparison.inventory = Some((machine, gpu, names));
                if app.comparison.report.is_none() {
                    if let Some(r) = report {
                        app.comparison.race = if r.samples.iter().any(|s| s.kind == Kind::Video) {
                            Kind::Video
                        } else {
                            Kind::Photo
                        };
                        app.comparison.report = Some(Arc::new(r));
                        app.comparison.status = "Last completed test".into()
                    }
                }
                app.comparison.discovering = false;
                cx.notify()
            });
        })
        .detach();
    }
    fn comparison_replay(&mut self, k: Kind, cx: &mut Context<Self>) {
        self.comparison.race = k;
        self.comparison.replay = Some(Instant::now());
        let length = self
            .comparison
            .report
            .as_ref()
            .map(|r| {
                r.summaries()
                    .iter()
                    .filter(|s| s.kind == k)
                    .filter_map(|s| s.ms)
                    .fold(0., f64::max)
            })
            .unwrap_or(0.);
        let start = self.comparison.replay.unwrap();
        cx.notify();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(33))
                    .await;
                let more = this
                    .update(cx, |a, cx| {
                        if a.comparison.replay != Some(start) {
                            return false;
                        }
                        if start.elapsed().as_secs_f64() * 1000. >= length {
                            a.comparison.replay = None;
                            cx.notify();
                            false
                        } else {
                            cx.notify();
                            true
                        }
                    })
                    .unwrap_or(false);
                if !more {
                    break;
                }
            }
        })
        .detach()
    }
    fn comparison_export_card(&mut self, copy: bool, window: &Window, cx: &mut Context<Self>) {
        let Some(r) = self.comparison.report.clone() else {
            return;
        };
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let owner = match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => Some(h.hwnd.get()),
            _ => None,
        };
        let svg = card_svg(&r);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { rf_win::bench::render_card(&svg, 1.5, &[]) })
                .await;
            let _ = this.update(cx, |app, cx| {
                let text = match result {
                    Ok(pic) if copy => {
                        if owner.is_some_and(|h| {
                            rf_win::clipboard::set_image(
                                HWND(h as *mut _),
                                pic.width,
                                pic.height,
                                &pic.rgba,
                                &pic.png,
                            )
                            .is_ok()
                        }) {
                            "Result card copied.".into()
                        } else {
                            "Could not copy card.".into()
                        }
                    }
                    Ok(pic) => {
                        use std::io::Write;
                        let dir = rf_win::known::KnownFolder::Downloads
                            .path()
                            .unwrap_or_else(std::env::temp_dir);
                        let p = rf_win::fileops::unique_name(&dir, "HyperMedia speed test", ".png");
                        match std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&p)
                            .and_then(|mut f| f.write_all(&pic.png))
                        {
                            Ok(()) => format!("Result card saved: {}", p.display()),
                            Err(e) => format!("Could not save card: {e}"),
                        }
                    }
                    Err(e) => format!("Could not draw card: {e}"),
                };
                app.message = Some(text.into());
                cx.notify()
            });
        })
        .detach();
    }
    pub(super) fn comparison_settings(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let c = &self.comparison;
        let running = c.cancel.is_some();
        let card = || {
            v_flex()
                .w_full()
                .gap_3()
                .p_4()
                .rounded(crate::theme::RADIUS)
                .border_1()
                .border_color(p.border)
                .bg(p.tile_bg)
        };
        let sub = |s: String| div().text_xs().text_color(p.text_secondary).child(s);
        let mut top = card().child(
            h_flex()
                .justify_between()
                .gap_2()
                .items_center()
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Speed test on this PC"),
                        )
                        .child(sub(match &c.inventory {
                            Some((m, g, _)) => format!(
                                "{} · {} GB RAM · {} · {} · {}",
                                m.cpu, m.ram_gb, m.disk, m.windows, g
                            ),
                            None => "Detecting installed media apps…".into(),
                        })),
                )
                .child(
                    press_button("comparison-all", self, cx)
                        .small()
                        .label(if c.report.is_some() {
                            "Run again"
                        } else {
                            "Run speed test"
                        })
                        .disabled(running || c.discovering)
                        .on_click(
                            cx.listener(|app, _, _, cx| app.comparison_start(true, true, cx)),
                        ),
                ),
        );
        let known = [
            "HyperMedia",
            "VLC",
            "Screenbox",
            "Windows Media Player",
            "Windows Photos",
            "ImageGlass",
            "IrfanView",
            "XnView MP",
            "MPC-HC",
            "MPC-BE",
        ];
        let mut chips = h_flex().gap_2().flex_wrap();
        for (i, name) in known.into_iter().enumerate() {
            let installed = name == "HyperMedia"
                || c.inventory
                    .as_ref()
                    .is_some_and(|(_, _, a)| a.iter().any(|n| n == name));
            let selected = installed && !c.excluded.iter().any(|n| n == name);
            let text = if installed {
                if selected {
                    format!("✓ {name}")
                } else {
                    name.to_owned()
                }
            } else {
                format!("{name} · not installed")
            };
            chips = chips.child(
                press_button(("comparison-app", i), self, cx)
                    .small()
                    .ghost()
                    .label(text)
                    .selected(selected)
                    .disabled(running || !installed || name == "HyperMedia")
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(i) = app.comparison.excluded.iter().position(|x| x == name) {
                            app.comparison.excluded.remove(i);
                        } else {
                            app.comparison.excluded.push(name.into())
                        }
                        cx.notify()
                    })),
            );
        }
        top=top.child(chips)
            .child(sub("Each app opens the same test files in turn. Three rotated runs; time to visible picture and resident RAM. Test windows briefly appear in front to verify video output. Keep other media apps closed and avoid touching the mouse or keyboard during testing. Results stay local.".into()))
            .child(h_flex().gap_2().flex_wrap()
                .child(press_button("comparison-video",self,cx).small().ghost().label("Test video").disabled(running||c.discovering).on_click(cx.listener(|a,_,_,cx|a.comparison_start(true,false,cx))))
                .child(press_button("comparison-photo",self,cx).small().ghost().label("Test photos").disabled(running||c.discovering).on_click(cx.listener(|a,_,_,cx|a.comparison_start(false,true,cx))))
                .child(press_button("comparison-stop",self,cx).small().ghost().label("Cancel").disabled(!running).on_click(cx.listener(|app,_,_,cx|{if let Some(c)=&app.comparison.cancel{c.store(true,Ordering::Release);app.comparison.status="Cancelling…".into();cx.notify()}}))))
            .child(sub(c.status.clone()));
        let mut out = v_flex().w_full().gap_2().child(top);
        if let Some(r) = &c.report {
            let rows = r.summaries();
            let race = c.race;
            let selected: Vec<_> = rows.iter().filter(|x| x.kind == race).collect();
            let max = selected.iter().filter_map(|x| x.ms).fold(1., f64::max);
            let elapsed = c
                .replay
                .map(|t| t.elapsed().as_secs_f64() * 1000.)
                .unwrap_or(f64::MAX);
            let mut graph = card()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Opening media, at real speed"),
                        )
                        .child(
                            press_button("comparison-replay", self, cx)
                                .small()
                                .ghost()
                                .label("Replay")
                                .on_click(
                                    cx.listener(move |a, _, _, cx| a.comparison_replay(race, cx)),
                                ),
                        ),
                )
                .child(
                    h_flex().gap_2().children(
                        [Kind::Video, Kind::Photo]
                            .into_iter()
                            .filter(|k| rows.iter().any(|x| x.kind == *k))
                            .map(|k| {
                                press_button(("comparison-race", k as usize), self, cx)
                                    .small()
                                    .ghost()
                                    .selected(race == k)
                                    .label(k.name())
                                    .on_click(
                                        cx.listener(move |a, _, _, cx| a.comparison_replay(k, cx)),
                                    )
                            }),
                    ),
                );
            for row in selected {
                let fraction = row.ms.map_or(0., |ms| elapsed.min(ms) / max).clamp(0., 1.) as f32;
                graph = graph.child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(
                            div()
                                .w(px(155.))
                                .flex_shrink_0()
                                .text_sm()
                                .truncate()
                                .child(row.app.clone()),
                        )
                        .child(div().flex_1().h(px(8.)).rounded_full().bg(p.divider).child(
                            div().h_full().rounded_full().w(relative(fraction)).bg(
                                if row.app == "HyperMedia" {
                                    p.accent
                                } else {
                                    p.text_secondary
                                },
                            ),
                        ))
                        .child(
                            div()
                                .w(px(88.))
                                .text_sm()
                                .text_right()
                                .child(fmt_ms(row.ms)),
                        ),
                );
            }
            out = out.child(graph);
            let mut details = card().child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Details: time and memory"),
            );
            for k in [Kind::Video, Kind::Photo] {
                let group: Vec<_> = rows.iter().filter(|x| x.kind == k).collect();
                if group.is_empty() {
                    continue;
                }
                details = details.child(
                    div()
                        .mt_2()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_sm()
                        .child(k.workload()),
                );
                for row in group {
                    let err = r
                        .samples
                        .iter()
                        .find(|s| s.app == row.app && s.kind == k && s.error.is_some())
                        .and_then(|s| s.error.clone());
                    details = details.child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .w(px(155.))
                                    .truncate()
                                    .text_sm()
                                    .child(row.app.clone()),
                            )
                            .child(div().w(px(96.)).text_sm().child(fmt_ms(row.ms)))
                            .child(sub(format!(
                                "RAM {} · {}/{} runs",
                                fmt_ram(row.ram),
                                row.valid,
                                row.total
                            ))),
                    );
                    if let Some(e) = err {
                        details = details.child(sub(e))
                    }
                }
            }
            out = out.child(details);
            out=out.child(card().child(div().font_weight(FontWeight::SEMIBOLD).child("Share your results"))
                .child(sub("The result card includes your PC specs and measured timings in one picture. It is created only when you copy or save it.".into()))
                .child(h_flex().gap_2().flex_wrap()
                    .child(press_button("comparison-copy-card",self,cx).small().ghost().label("Copy card").on_click(cx.listener(|a,_,w,cx|a.comparison_export_card(true,w,cx))))
                    .child(press_button("comparison-image",self,cx).small().ghost().label("Save card").on_click(cx.listener(|a,_,w,cx|a.comparison_export_card(false,w,cx))))
                    .child(press_button("comparison-copy",self,cx).small().ghost().label("Copy text").on_click(cx.listener(|a,_,_,cx|{if let Some(r)=&a.comparison.report{let mut text=format!("HyperMedia speed test · {} · {} · {} GB RAM\n",r.date,r.machine.cpu,r.machine.ram_gb);for row in r.summaries(){text.push_str(&format!("{} · {}: {} · RAM {} · {}/{} runs\n",row.kind.name(),row.app,fmt_ms(row.ms),fmt_ram(row.ram),row.valid,row.total));}cx.write_to_clipboard(ClipboardItem::new_string(text));a.message=Some("Results copied.".into());cx.notify()}})))
                    .child(press_button("comparison-copy-json",self,cx).small().ghost().label("Copy details").on_click(cx.listener(|a,_,_,cx|{if let Some(r)=&a.comparison.report{if let Ok(s)=serde_json::to_string_pretty(r.as_ref()){cx.write_to_clipboard(ClipboardItem::new_string(s));a.message=Some("Detailed report copied.".into());cx.notify()}}})))));
            out=out.child(sub("Medians of verified runs. Time includes starting a fresh process and displaying the test picture. OS caches are not flushed. RAM is resident memory of the main process; unavailable measurements are not treated as zero.".into()));
        }
        out
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn medians() {
        assert_eq!(median(vec![1., 8., 5., 2.]), Some(3.5));
        assert_eq!(median(vec![f64::NAN]), None)
    }
    #[test]
    fn no_unverified_as_zero() {
        let r = Report {
            date: "test".into(),
            version: "test".into(),
            machine: Default::default(),
            gpu: "GPU".into(),
            cancelled: false,
            samples: vec![Sample {
                app: "VLC".into(),
                kind: Kind::Video,
                trial: 1,
                first_ms: None,
                ram_mib: None,
                error: Some("failed".into()),
            }],
        };
        let row = &r.summaries()[0];
        assert_eq!(row.valid, 0);
        assert_eq!(row.ms, None);
        assert!(card_svg(&r).contains("Unavailable"))
    }
}
