//! Files for Explorer: dragged out of HostForge, or copied and pasted.
//!
//! Files of a server are offered as "delayed contents": Explorer first asks for
//! the list of names, then reads each file as a stream while it copies, with
//! its own progress window. The object that answers lives in a multi-threaded
//! apartment of its own, so none of that ever runs on the window's thread.

use super::error::{FsError, Kind, Result};
use super::ops::Found;
use super::path::{local_child, name_of, partial_name};
use super::transfer::{Engine, TaskOut, Work};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;
use windows::core::{implement, w, Error, Interface, HRESULT};
use windows::Win32::Foundation::{BOOL, DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC, DV_E_LINDEX, E_FAIL, E_NOTIMPL, E_POINTER, HGLOBAL, OLE_E_ADVISENOTSUPPORTED, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION, STG_E_READFAULT, S_FALSE, S_OK};
use windows::Win32::System::Com::Marshal::CoMarshalInterThreadInterfaceInStream;
use windows::Win32::System::Com::StructuredStorage::CoGetInterfaceAndReleaseStream;
use windows::Win32::System::Com::{
    CoInitializeEx, IAdviseSink, IBindCtx, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, ISequentialStream_Impl, IStream, IStream_Impl, COINIT_MULTITHREADED, DATADIR_GET, DVASPECT_CONTENT, FORMATETC, LOCKTYPE, STATFLAG, STATSTG, STGC, STGMEDIUM, STGMEDIUM_0, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END,
    STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
use windows::Win32::System::Ole::{DoDragDrop, IDropSource, IDropSource_Impl, OleGetClipboard, OleInitialize, OleSetClipboard, ReleaseStgMedium, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{DragQueryFileW, IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl, SHCreateStdEnumFmtEtc, DROPFILES, FD_ATTRIBUTES, FD_FILESIZE, FD_PROGRESSUI, FD_UNICODE, FD_WRITESTIME, FILEDESCRIPTORW, HDROP};

const CF_HDROP: u16 = 15;

struct Formats {
    list: u16,
    contents: u16,
    effect: u16,
}

fn formats() -> &'static Formats {
    static F: OnceLock<Formats> = OnceLock::new();
    F.get_or_init(|| unsafe {
        Formats { list: RegisterClipboardFormatW(w!("FileGroupDescriptorW")) as u16, contents: RegisterClipboardFormatW(w!("FileContents")) as u16, effect: RegisterClipboardFormatW(w!("Preferred DropEffect")) as u16 }
    })
}

/// One file or folder, with its path below the place where it is dropped.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// With `\`, every part checked to be a plain Windows name.
    pub rel: String,
    pub remote: String,
    pub dir: bool,
    pub size: u64,
    pub mtime: Option<i64>,
}

/// Where the files come from.
pub trait Feed: Send + Sync {
    /// May wait: large folders take a moment to read.
    fn items(&self) -> Result<Arc<Vec<Item>>>;
    fn read(&self, remote: &str, offset: u64) -> tokio::sync::mpsc::Receiver<Result<Vec<u8>>>;
}

// ---- Files of a server -----------------------------------------------------------

#[derive(Default)]
struct Scan {
    done: Mutex<Option<Result<Arc<Vec<Item>>>>>,
    ready: Condvar,
    stop: AtomicBool,
}

pub struct Remote {
    engine: Arc<Engine>,
    site: String,
    scan: Arc<Scan>,
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.scan.stop.store(true, Ordering::Relaxed);
    }
}

/// The path of a dropped item; `None` if Windows would not take the name.
fn rel_path(top: &str, below: &str) -> Option<String> {
    let mut p = PathBuf::new();
    for part in std::iter::once(top).chain(below.split('/').filter(|x| !x.is_empty())) {
        let next = local_child(Path::new("x"), part)?;
        p.push(next.file_name()?);
    }
    let s = p.to_string_lossy().into_owned();
    // The list has room for 259 characters.
    (s.encode_utf16().count() < 260).then_some(s)
}

/// Turns what was selected, and what was found in the folders, into the list.
pub fn build(roots: &[(String, bool, u64, Option<i64>)], trees: &[(usize, Vec<Found>)]) -> Vec<Item> {
    let mut out = Vec::new();
    let mut used = std::collections::HashSet::new();
    let mut add = |rel: Option<String>, remote: String, dir: bool, size: u64, mtime: Option<i64>| {
        if let Some(rel) = rel {
            if used.insert(rel.to_lowercase()) {
                out.push(Item { rel, remote, dir, size, mtime });
            }
        }
    };
    for (i, (path, dir, size, mtime)) in roots.iter().enumerate() {
        let top = name_of(path);
        add(rel_path(top, ""), path.clone(), *dir, *size, *mtime);
        for f in trees.iter().filter(|t| t.0 == i).flat_map(|t| &t.1) {
            let e = &f.entry;
            if e.kind == super::types::FileKind::Other || (e.is_link() && e.to_dir) {
                continue;
            }
            let remote = f.rel.split('/').fold(path.clone(), |d, n| super::path::join(&d, n));
            add(rel_path(top, &f.rel), remote, e.is_dir(), e.size, e.mtime);
        }
    }
    // Folders first, each before what is in it.
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.rel.cmp(&b.rel)));
    out
}

impl Remote {
    /// Starts reading the selected folders at once, in the background.
    pub fn new(engine: Arc<Engine>, site: &str, roots: Vec<(String, bool, u64, Option<i64>)>) -> Remote {
        let scan = Arc::new(Scan::default());
        let (s, e, site2) = (scan.clone(), engine.clone(), site.to_string());
        std::thread::spawn(move || {
            let r = (|| {
                let mut trees = Vec::new();
                for (i, r) in roots.iter().enumerate().filter(|r| r.1 .1) {
                    let h = e.task(&site2, Work::Scan { root: r.0.clone(), masks: Default::default() }).map_err(|m| FsError::new(Kind::Other, m))?;
                    loop {
                        if s.stop.load(Ordering::Relaxed) {
                            return Err(FsError::cancelled());
                        }
                        match h.result.recv_timeout(Duration::from_millis(100)) {
                            Ok(Ok(TaskOut::Tree(t))) => {
                                trees.push((i, t.items));
                                break;
                            }
                            Ok(Err(e)) => return Err(e),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                            _ => return Err(FsError::cancelled()),
                        }
                    }
                }
                Ok(Arc::new(build(&roots, &trees)))
            })();
            *s.done.lock().unwrap() = Some(r);
            s.ready.notify_all();
        });
        Remote { engine, site: site.into(), scan }
    }
}

impl Feed for Remote {
    fn items(&self) -> Result<Arc<Vec<Item>>> {
        let mut g = self.scan.done.lock().unwrap();
        loop {
            if let Some(r) = &*g {
                return r.clone();
            }
            g = self.scan.ready.wait(g).unwrap();
        }
    }
    fn read(&self, remote: &str, offset: u64) -> tokio::sync::mpsc::Receiver<Result<Vec<u8>>> {
        self.engine.reader(&self.site, remote, offset)
    }
}

// ---- The data object ---------------------------------------------------------------

enum Content {
    Server(Arc<dyn Feed>),
    /// Files that are on this PC already.
    Local(Vec<PathBuf>),
}

#[implement(IDataObject, IDataObjectAsyncCapability)]
struct Object {
    content: Content,
    is_async: AtomicBool,
    running: AtomicBool,
}

fn global(bytes: &[u8]) -> windows::core::Result<HGLOBAL> {
    unsafe {
        let g = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len().max(1))?;
        let p = GlobalLock(g) as *mut u8;
        if p.is_null() {
            return Err(E_FAIL.into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(g);
        Ok(g)
    }
}

fn medium(bytes: &[u8]) -> windows::core::Result<STGMEDIUM> {
    Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: global(bytes)? }, pUnkForRelease: Default::default() })
}

fn as_bytes<T>(t: &T) -> &[u8] {
    // Only for plain Windows structures without padding.
    unsafe { std::slice::from_raw_parts(t as *const T as *const u8, std::mem::size_of::<T>()) }
}

pub fn descriptor(items: &[Item]) -> Vec<u8> {
    let mut out = (items.len() as u32).to_le_bytes().to_vec();
    for i in items {
        let mut d = FILEDESCRIPTORW { dwFlags: (FD_ATTRIBUTES.0 | FD_PROGRESSUI.0 | FD_UNICODE.0) as u32, dwFileAttributes: if i.dir { 0x10 } else { 0x80 }, ..Default::default() };
        if !i.dir {
            d.dwFlags |= FD_FILESIZE.0 as u32;
            d.nFileSizeHigh = (i.size >> 32) as u32;
            d.nFileSizeLow = i.size as u32;
        }
        if let Some(t) = i.mtime {
            // 100 ns steps since 1601.
            let ft = (t + 11_644_473_600).max(0) as u64 * 10_000_000;
            d.dwFlags |= FD_WRITESTIME.0 as u32;
            d.ftLastWriteTime.dwLowDateTime = ft as u32;
            d.ftLastWriteTime.dwHighDateTime = (ft >> 32) as u32;
        }
        let mut name = [0u16; 260];
        for (a, b) in name.iter_mut().zip(i.rel.encode_utf16().take(259)) {
            *a = b;
        }
        d.cFileName = name;
        out.extend_from_slice(as_bytes(&d));
    }
    out
}

fn hdrop(paths: &[PathBuf]) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    let h = DROPFILES { pFiles: std::mem::size_of::<DROPFILES>() as u32, fWide: true.into(), ..Default::default() };
    let mut out = as_bytes(&h).to_vec();
    for p in paths {
        for c in p.as_os_str().encode_wide().chain([0]) {
            out.extend_from_slice(&c.to_le_bytes());
        }
    }
    out.extend_from_slice(&[0, 0]);
    out
}

fn wants(f: *const FORMATETC) -> Option<FORMATETC> {
    unsafe { f.as_ref() }.copied().filter(|f| f.dwAspect == DVASPECT_CONTENT.0)
}

impl Object_Impl {
    fn offered(&self) -> Vec<FORMATETC> {
        let f = |cf, tymed: i32| FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: tymed as u32 };
        match self.content {
            Content::Server(_) => vec![f(formats().list, TYMED_HGLOBAL.0), f(formats().contents, TYMED_ISTREAM.0), f(formats().effect, TYMED_HGLOBAL.0)],
            Content::Local(_) => vec![f(CF_HDROP, TYMED_HGLOBAL.0), f(formats().effect, TYMED_HGLOBAL.0)],
        }
    }
}

impl IDataObject_Impl for Object_Impl {
    fn GetData(&self, f: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        let f = wants(f).ok_or(DV_E_FORMATETC)?;
        if !self.offered().iter().any(|o| o.cfFormat == f.cfFormat && o.tymed & f.tymed != 0) {
            return Err(DV_E_FORMATETC.into());
        }
        if f.cfFormat == formats().effect {
            return medium(&DROPEFFECT_COPY.0.to_le_bytes());
        }
        match &self.content {
            Content::Local(p) => medium(&hdrop(p)),
            Content::Server(feed) => {
                let items = feed.items().map_err(|e| Error::new(E_FAIL, e.message))?;
                if f.cfFormat == formats().list {
                    return medium(&descriptor(&items));
                }
                let i = usize::try_from(f.lindex).ok().and_then(|i| items.get(i)).filter(|i| !i.dir).ok_or(DV_E_LINDEX)?;
                let s: IStream = Stream { feed: feed.clone(), item: i.clone(), at: Mutex::new(At { pos: 0, from: None, rest: Vec::new() }) }.into();
                Ok(STGMEDIUM { tymed: TYMED_ISTREAM.0 as u32, u: STGMEDIUM_0 { pstm: std::mem::ManuallyDrop::new(Some(s)) }, pUnkForRelease: Default::default() })
            }
        }
    }
    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> {
        Err(DV_E_FORMATETC.into())
    }
    fn QueryGetData(&self, f: *const FORMATETC) -> HRESULT {
        match wants(f) {
            Some(f) if self.offered().iter().any(|o| o.cfFormat == f.cfFormat && o.tymed & f.tymed != 0) => S_OK,
            _ => DV_E_FORMATETC,
        }
    }
    fn GetCanonicalFormatEtc(&self, f: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        unsafe {
            if f.is_null() || out.is_null() {
                return E_POINTER;
            }
            *out = *f;
            (*out).ptd = std::ptr::null_mut();
        }
        DATA_S_SAMEFORMATETC
    }
    fn SetData(&self, _: *const FORMATETC, m: *const STGMEDIUM, release: BOOL) -> windows::core::Result<()> {
        // Explorer reports what it did ("Performed DropEffect"). Nothing here
        // depends on it, but a refusal would look like an error.
        if release.as_bool() && !m.is_null() {
            unsafe { ReleaseStgMedium(m as *mut STGMEDIUM) };
        }
        Ok(())
    }
    fn EnumFormatEtc(&self, dir: u32) -> windows::core::Result<IEnumFORMATETC> {
        if dir != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&self.offered()) }
    }
    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Option<&IAdviseSink>) -> windows::core::Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// Tells Explorer to copy on a thread of its own, so that neither its window
/// nor ours stands still.
impl IDataObjectAsyncCapability_Impl for Object_Impl {
    fn SetAsyncMode(&self, on: BOOL) -> windows::core::Result<()> {
        self.is_async.store(on.as_bool(), Ordering::Relaxed);
        Ok(())
    }
    fn GetAsyncMode(&self) -> windows::core::Result<BOOL> {
        Ok(self.is_async.load(Ordering::Relaxed).into())
    }
    fn StartOperation(&self, _: Option<&IBindCtx>) -> windows::core::Result<()> {
        self.running.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn InOperation(&self) -> windows::core::Result<BOOL> {
        Ok(self.running.load(Ordering::Relaxed).into())
    }
    fn EndOperation(&self, _: HRESULT, _: Option<&IBindCtx>, _: u32) -> windows::core::Result<()> {
        self.running.store(false, Ordering::Relaxed);
        Ok(())
    }
}

// ---- One file as a stream ------------------------------------------------------------

struct At {
    pos: u64,
    from: Option<tokio::sync::mpsc::Receiver<Result<Vec<u8>>>>,
    /// Received but not read yet.
    rest: Vec<u8>,
}

#[implement(IStream)]
struct Stream {
    feed: Arc<dyn Feed>,
    item: Item,
    at: Mutex<At>,
}

impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, to: *mut core::ffi::c_void, len: u32, got: *mut u32) -> HRESULT {
        if to.is_null() {
            return E_POINTER;
        }
        let out = unsafe { std::slice::from_raw_parts_mut(to as *mut u8, len as usize) };
        let mut at = self.at.lock().unwrap();
        let mut n = 0;
        let mut tries = 0;
        let mut r = S_OK;
        while n < out.len() {
            if !at.rest.is_empty() {
                let k = at.rest.len().min(out.len() - n);
                out[n..n + k].copy_from_slice(&at.rest[..k]);
                at.rest.drain(..k);
                at.pos += k as u64;
                n += k;
                continue;
            }
            if at.pos >= self.item.size {
                r = S_FALSE;
                break;
            }
            if at.from.is_none() {
                at.from = Some(self.feed.read(&self.item.remote, at.pos));
            }
            // A thread of the COM pool, never one of the network's.
            match at.from.as_mut().and_then(|f| f.blocking_recv()) {
                Some(Ok(b)) => {
                    tries = 0;
                    at.rest = b;
                }
                // Broken, or shorter than announced: go on from here, a few times.
                end => {
                    at.from = None;
                    let again = !matches!(&end, Some(Err(e)) if !e.transient());
                    if !again || tries >= 3 {
                        r = STG_E_READFAULT;
                        break;
                    }
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(500 * tries));
                }
            }
        }
        if !got.is_null() {
            unsafe { *got = n as u32 };
        }
        r
    }
    fn Write(&self, _: *const core::ffi::c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for Stream_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, new: *mut u64) -> windows::core::Result<()> {
        let mut at = self.at.lock().unwrap();
        let base = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => at.pos as i64,
            STREAM_SEEK_END => self.item.size as i64,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let to = base.checked_add(by).filter(|t| *t >= 0).ok_or(STG_E_INVALIDFUNCTION)? as u64;
        if to != at.pos {
            *at = At { pos: to, from: None, rest: Vec::new() };
        }
        if !new.is_null() {
            unsafe { *new = to };
        }
        Ok(())
    }
    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }
    fn CopyTo(&self, to: Option<&IStream>, len: u64, read: *mut u64, wrote: *mut u64) -> windows::core::Result<()> {
        let to = to.ok_or(E_POINTER)?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0;
        while total < len {
            let (mut n, mut w) = (0, 0);
            let r = self.Read(buf.as_mut_ptr() as _, buf.len().min((len - total).min(u32::MAX as u64) as usize) as u32, &mut n);
            r.ok()?;
            if n == 0 {
                break;
            }
            unsafe { to.Write(buf.as_ptr() as _, n, Some(&mut w)).ok()? };
            if w != n {
                return Err(E_FAIL.into());
            }
            total += n as u64;
        }
        for p in [read, wrote] {
            if !p.is_null() {
                unsafe { *p = total };
            }
        }
        Ok(())
    }
    fn Commit(&self, _: &STGC) -> windows::core::Result<()> {
        Ok(())
    }
    fn Revert(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn Stat(&self, out: *mut STATSTG, _: &STATFLAG) -> windows::core::Result<()> {
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        // No name: the caller would have to free it, and nobody needs it.
        unsafe { out.write(STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: self.item.size, ..Default::default() }) };
        Ok(())
    }
    fn Clone(&self) -> windows::core::Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

// ---- The apartment the objects live in ----------------------------------------------------

type Task = Box<dyn FnOnce() + Send>;

/// Runs something on the one thread that keeps the multi-threaded apartment alive.
fn in_mta(t: Task) {
    static TX: OnceLock<Mutex<std::sync::mpsc::Sender<Task>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Task>();
        std::thread::Builder::new()
            .name("hostforge-ole".into())
            .spawn(move || {
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                for t in rx {
                    t();
                }
            })
            .expect("thread");
        Mutex::new(tx)
    });
    let _ = tx.lock().unwrap().send(t);
}

struct Carried(isize);
unsafe impl Send for Carried {}

/// Creates the object in the other apartment and returns a way to it for the
/// calling thread (which needs COM).
fn create(content: Content) -> std::result::Result<IDataObject, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    in_mta(Box::new(move || {
        let o: IDataObject = Object { content, is_async: AtomicBool::new(true), running: AtomicBool::new(false) }.into();
        let s = unsafe { CoMarshalInterThreadInterfaceInStream(&IDataObject::IID, &o) };
        let _ = tx.send(s.map(|s| Carried(s.into_raw() as isize)).map_err(|e| e.message()));
    }));
    let Carried(p) = rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "Windows did not answer.".to_string())??;
    unsafe {
        let s = IStream::from_raw(p as *mut _);
        // This call releases the stream itself.
        let r = CoGetInterfaceAndReleaseStream(&s);
        std::mem::forget(s);
        r.map_err(|e: Error| e.message())
    }
}

pub fn server_files(feed: Arc<dyn Feed>) -> std::result::Result<IDataObject, String> {
    create(Content::Server(feed))
}

pub fn local_files(paths: Vec<PathBuf>) -> std::result::Result<IDataObject, String> {
    create(Content::Local(paths))
}

#[implement(IDropSource)]
struct Source;

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }
    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Lets the user drag the files on, out of the window. Returns when the mouse
/// button is released; copying goes on by itself. `true`: something took them.
pub fn drag(o: &IDataObject) -> bool {
    let src: IDropSource = Source.into();
    let mut effect = DROPEFFECT_NONE;
    // Only copying: nothing is ever removed from the server or this PC.
    let r = unsafe { DoDragDrop(o, &src, DROPEFFECT_COPY, &mut effect) };
    r == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE
}

// ---- Clipboard -------------------------------------------------------------------------------

/// Whether the clipboard still holds this object. Windows says "no" with
/// S_FALSE, a success code, which the wrapper in the `windows` crate cannot tell
/// from "yes": taken for "yes", HostForge would paste old files and clear what
/// another program copied.
fn on_clipboard(o: &IDataObject) -> bool {
    #[link(name = "ole32")]
    extern "system" {
        fn OleIsCurrentClipboard(o: *mut std::ffi::c_void) -> windows::core::HRESULT;
    }
    unsafe { OleIsCurrentClipboard(o.as_raw()) == S_OK }
}

/// Files offered to other programs by "Copy". Withdrawn when HostForge ends.
pub struct Clip(IDataObject);

pub fn copy(o: IDataObject) -> std::result::Result<Clip, String> {
    unsafe {
        let _ = OleInitialize(None);
        OleSetClipboard(&o).map_err(|e| format!("Windows did not take the files: {}", e.message()))?;
    }
    Ok(Clip(o))
}

impl Clip {
    /// Still what "Paste" would give.
    pub fn is_current(&self) -> bool {
        on_clipboard(&self.0)
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        if self.is_current() {
            let _ = unsafe { OleSetClipboard(None) };
        }
    }
}

/// The files somebody copied in Explorer.
pub fn copied_files() -> Vec<PathBuf> {
    unsafe {
        let _ = OleInitialize(None);
        OleGetClipboard().map(|o| files_in(&o)).unwrap_or_default()
    }
}

pub fn files_in(o: &IDataObject) -> Vec<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let f = FORMATETC { cfFormat: CF_HDROP, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
    unsafe {
        let Ok(mut m) = o.GetData(&f) else { return vec![] };
        let g = m.u.hGlobal;
        let mut out = Vec::new();
        if !g.is_invalid() && GlobalSize(g) > std::mem::size_of::<DROPFILES>() {
            let h = HDROP(g.0);
            for i in 0..DragQueryFileW(h, u32::MAX, None) {
                let mut b = vec![0u16; DragQueryFileW(h, i, None) as usize + 1];
                let n = DragQueryFileW(h, i, Some(&mut b)) as usize;
                out.push(PathBuf::from(std::ffi::OsString::from_wide(&b[..n])));
            }
        }
        ReleaseStgMedium(&mut m);
        out
    }
}

/// Unfinished copies are not worth offering.
pub fn is_partial(name: &str) -> bool {
    name == partial_name(name.trim_end_matches(super::path::PART))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use windows::Win32::System::Com::{CoUninitialize, COINIT_APARTMENTTHREADED};

    struct Fake {
        items: Arc<Vec<Item>>,
        threads: Mutex<Vec<std::thread::ThreadId>>,
        opened: AtomicUsize,
        /// Cuts the first connection after this many bytes.
        cut: usize,
        gone: Arc<AtomicBool>,
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            self.gone.store(true, Ordering::SeqCst);
        }
    }
    fn body(size: u64) -> Vec<u8> {
        (0..size).map(|i| (i * 7 + i / 251) as u8).collect()
    }
    impl Feed for Fake {
        fn items(&self) -> Result<Arc<Vec<Item>>> {
            self.threads.lock().unwrap().push(std::thread::current().id());
            Ok(self.items.clone())
        }
        fn read(&self, remote: &str, offset: u64) -> tokio::sync::mpsc::Receiver<Result<Vec<u8>>> {
            let size = self.items.iter().find(|i| i.remote == remote).unwrap().size;
            let first = self.opened.fetch_add(1, Ordering::SeqCst) == 0;
            let (tx, rx) = tokio::sync::mpsc::channel(2);
            let cut = if first { self.cut } else { usize::MAX };
            std::thread::spawn(move || {
                let b = body(size);
                let mut sent = 0;
                for c in b[(offset as usize).min(b.len())..].chunks(1000) {
                    if sent >= cut {
                        let _ = tx.blocking_send(Err(FsError::new(Kind::Network, "cut")));
                        return;
                    }
                    if tx.blocking_send(Ok(c.to_vec())).is_err() {
                        return;
                    }
                    sent += c.len();
                }
            });
            rx
        }
    }

    fn fmt(cf: u16, i: i32, t: i32) -> FORMATETC {
        FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: i, tymed: t as u32 }
    }
    fn bytes(mut m: STGMEDIUM) -> Vec<u8> {
        unsafe {
            let g = m.u.hGlobal;
            let v = std::slice::from_raw_parts(GlobalLock(g) as *const u8, GlobalSize(g)).to_vec();
            let _ = GlobalUnlock(g);
            ReleaseStgMedium(&mut m);
            v
        }
    }
    /// On a thread like the window's.
    fn sta(f: impl FnOnce() + Send + 'static) {
        std::thread::spawn(|| unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            f();
            CoUninitialize();
        })
        .join()
        .unwrap();
    }

    #[test]
    fn explorer_reads_files_through_the_object() {
        sta(|| unsafe {
            let item = |rel: &str, dir, size| Item { rel: rel.into(), remote: format!("/{rel}"), dir, size, mtime: Some(1_700_000_000) };
            let gone = Arc::new(AtomicBool::new(false));
            let feed = Arc::new(Fake { items: Arc::new(vec![item("d", true, 0), item("d\\ڕۆژ.bin", false, 100_123), item("huge", false, 5 << 30), item("empty", false, 0)]), threads: Default::default(), opened: Default::default(), cut: 40_000, gone: gone.clone() });
            let o = server_files(feed.clone()).unwrap();
            let fm = formats();
            assert_eq!(o.QueryGetData(&fmt(fm.list, -1, TYMED_HGLOBAL.0)), S_OK);
            assert_eq!(o.QueryGetData(&fmt(CF_HDROP, -1, TYMED_HGLOBAL.0)), DV_E_FORMATETC);
            let mut got = [FORMATETC::default(); 8];
            let mut n = 0;
            let _ = o.EnumFormatEtc(DATADIR_GET.0 as u32).unwrap().Next(&mut got, Some(&mut n));
            assert_eq!(n, 3);

            let list = bytes(o.GetData(&fmt(fm.list, -1, TYMED_HGLOBAL.0)).unwrap());
            assert_eq!(list[..4], 4u32.to_le_bytes());
            let one = std::mem::size_of::<FILEDESCRIPTORW>();
            assert_eq!(one, 592);
            let at = |i: usize| (list.as_ptr().add(4 + i * one) as *const FILEDESCRIPTORW).read_unaligned();
            let (d, f, h) = (at(0), at(1), at(2));
            assert_eq!({ d.dwFileAttributes }, 0x10);
            let name = { f.cFileName };
            assert_eq!(String::from_utf16_lossy(&name[..name.iter().position(|c| *c == 0).unwrap()]), "d\\ڕۆژ.bin");
            assert_eq!(((h.nFileSizeHigh as u64) << 32) | h.nFileSizeLow as u64, 5 << 30);

            // The contents, with a connection that breaks in the middle.
            let mut m = o.GetData(&fmt(fm.contents, 1, TYMED_ISTREAM.0)).unwrap();
            let s: IStream = (*m.u.pstm).clone().unwrap();
            let mut all = Vec::new();
            let mut buf = vec![0u8; 7777];
            loop {
                let mut n = 0;
                let r = s.Read(buf.as_mut_ptr() as _, buf.len() as u32, Some(&mut n));
                assert!(r.is_ok(), "{r:?}");
                all.extend_from_slice(&buf[..n as usize]);
                if n < buf.len() as u32 {
                    break;
                }
            }
            assert!(all == body(100_123), "{} bytes", all.len());
            assert_eq!(feed.opened.load(Ordering::SeqCst), 2);
            let mut pos = 0;
            s.Seek(100_000, STREAM_SEEK_SET, Some(&mut pos)).unwrap();
            let mut n = 0;
            let _ = s.Read(buf.as_mut_ptr() as _, 7777, Some(&mut n));
            assert_eq!((pos, n, &buf[..123]), (100_000, 123, &body(100_123)[100_000..]));
            let mut st = STATSTG::default();
            s.Stat(&mut st, windows::Win32::System::Com::STATFLAG_NONAME).unwrap();
            assert_eq!(st.cbSize, 100_123);
            drop(s);
            ReleaseStgMedium(&mut m);
            assert!(o.GetData(&fmt(fm.contents, 0, TYMED_ISTREAM.0)).is_err(), "a folder has no contents");
            assert!(o.GetData(&fmt(fm.contents, 99, TYMED_ISTREAM.0)).is_err());

            let a: IDataObjectAsyncCapability = o.cast().unwrap();
            assert!(a.GetAsyncMode().unwrap().as_bool());
            a.StartOperation(None).unwrap();
            assert!(a.InOperation().unwrap().as_bool());
            a.EndOperation(S_OK, None, 1).unwrap();
            assert!(!a.InOperation().unwrap().as_bool());

            // None of it ran on this thread, which stands for the window's.
            let me = std::thread::current().id();
            let t = feed.threads.lock().unwrap().clone();
            assert!(!t.is_empty() && t.iter().all(|x| *x != me));
            drop((a, o, feed));
            for _ in 0..200 {
                if gone.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the object was not released");
        });
    }

    #[test]
    fn local_files_round_trip() {
        sta(|| {
            let p = vec![PathBuf::from(r"C:\a b\x.txt"), PathBuf::from(r"D:\سڵاو")];
            let o = local_files(p.clone()).unwrap();
            assert_eq!(files_in(&o), p);
            let feed = Arc::new(Fake { items: Default::default(), threads: Default::default(), opened: Default::default(), cut: 0, gone: Default::default() });
            assert!(files_in(&server_files(feed).unwrap()).is_empty());
        });
    }

    /// Only asks who owns the clipboard: its contents are not read or changed.
    #[test]
    fn files_that_are_not_on_the_clipboard_are_not_taken_for_current() {
        sta(|| unsafe {
            OleInitialize(None).unwrap();
            let o = local_files(vec![PathBuf::from(r"C:\a.txt")]).unwrap();
            assert!(windows::Win32::System::Ole::OleIsCurrentClipboard(&o).is_ok(), "the wrapper calls this a success");
            assert!(!on_clipboard(&o));
            windows::Win32::System::Ole::OleUninitialize();
        });
    }

    #[test]
    fn names_are_checked() {
        let f = |rel: &str, dir| Found { rel: rel.into(), entry: super::super::types::Entry { name: rel.into(), kind: if dir { super::super::types::FileKind::Dir } else { super::super::types::FileKind::File }, ..Default::default() } };
        let roots = [("/srv/web".to_string(), true, 0, None), ("/srv/CON".into(), false, 1, None), ("/srv/a\\b".into(), false, 1, None)];
        let l = build(&roots, &[(0, vec![f("in/x.txt", false), f("in", true), f("C:", true), f("in/..\\up", false), f(&"n".repeat(300), false)])]);
        assert_eq!(l.iter().map(|i| i.rel.as_str()).collect::<Vec<_>>(), ["web", "web\\in", "web\\in\\x.txt"]);
        assert_eq!(l[2].remote, "/srv/web/in/x.txt");
        assert!(is_partial("a.txt.hfpart") && !is_partial("a.txt"));
    }
}
