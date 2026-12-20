use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFinalPathNameByHandleW, GetVolumePathNameW, OpenFileById, FileIdType, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_NAME_NORMALIZED, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    CREATE_USN_JOURNAL_DATA, FSCTL_CREATE_USN_JOURNAL, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
    FSCTL_READ_USN_JOURNAL, READ_USN_JOURNAL_DATA_V0, USN_JOURNAL_DATA_V0,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

const STATE: &str = "usn";

fn why(msg: &str) {
    if std::env::var_os("GPP_DEBUG").is_some() {
        eprintln!("gpp usn: {msg}");
    }
}
const SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn volume_of(root: &Path) -> Option<Vec<u16>> {
    let w = wide(root.as_os_str());
    let mut buf = [0u16; 512];
    if unsafe { GetVolumePathNameW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } == 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0)?;
    let mut vol = String::from_utf16_lossy(&buf[..len]);
    if let Some(rest) = vol.strip_prefix(r"\\?\") {
        vol = rest.to_string();
    }
    let vol = vol.trim_end_matches('\\');
    if vol.len() != 2 || !vol.ends_with(':') {
        return None;
    }
    Some(wide(OsStr::new(&format!(r"\\.\{vol}"))))
}

fn open_volume(root: &Path) -> Option<(Handle, bool)> {
    let Some(name) = volume_of(root) else {
        why(&format!("no drive letter for {}", root.display()));
        return None;
    };
    for (access, privileged) in [(GENERIC_READ, true), (0, false)] {
        let h = unsafe {
            CreateFileW(name.as_ptr(), access, SHARE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
        };
        if h != INVALID_HANDLE_VALUE && !h.is_null() {
            return Some((Handle(h), privileged));
        }
        why(&format!("open volume (admin={privileged}): {}", std::io::Error::last_os_error()));
    }
    None
}

fn query(vol: &Handle) -> Option<USN_JOURNAL_DATA_V0> {
    if let Some(d) = query_once(vol) {
        return Some(d);
    }
    let err = std::io::Error::last_os_error();
    why(&format!("query journal: {err}"));
    if err.raw_os_error() != Some(1179) {
        return None;
    }
    let create = CREATE_USN_JOURNAL_DATA { MaximumSize: 32 << 20, AllocationDelta: 8 << 20 };
    let mut got = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            vol.0,
            FSCTL_CREATE_USN_JOURNAL,
            &create as *const _ as *const _,
            std::mem::size_of::<CREATE_USN_JOURNAL_DATA>() as u32,
            std::ptr::null_mut(),
            0,
            &mut got,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        why(&format!("create journal: {}", std::io::Error::last_os_error()));
        return None;
    }
    why("created a change journal on this volume");
    query_once(vol)
}

fn query_once(vol: &Handle) -> Option<USN_JOURNAL_DATA_V0> {
    let mut data: USN_JOURNAL_DATA_V0 = unsafe { std::mem::zeroed() };
    let mut got = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            vol.0,
            FSCTL_QUERY_USN_JOURNAL,
            std::ptr::null(),
            0,
            &mut data as *mut _ as *mut _,
            std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32,
            &mut got,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(data)
}

pub struct Position {
    journal: u64,
    usn: i64,
}

pub fn position(root: &Path) -> Option<Position> {
    let (vol, _) = open_volume(root)?;
    let j = query(&vol)?;
    Some(Position { journal: j.UsnJournalID, usn: j.NextUsn })
}

pub fn save(store_dir: &Path, p: &Position) {
    let _ = std::fs::write(store_dir.join(STATE), format!("{} {}\n", p.journal, p.usn));
}

fn load(store_dir: &Path) -> Option<Position> {
    let s = std::fs::read_to_string(store_dir.join(STATE)).ok()?;
    let mut it = s.split_whitespace();
    Some(Position { journal: it.next()?.parse().ok()?, usn: it.next()?.parse().ok()? })
}

fn path_of(vol: &Handle, frn: u64) -> Option<PathBuf> {
    let desc = FILE_ID_DESCRIPTOR {
        dwSize: std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: FileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: frn as i64 },
    };
    let h = unsafe { OpenFileById(vol.0, &desc, 0, SHARE, std::ptr::null(), FILE_FLAG_BACKUP_SEMANTICS) };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return None;
    }
    let h = Handle(h);
    let mut buf = vec![0u16; 1024];
    loop {
        let n = unsafe { GetFinalPathNameByHandleW(h.0, buf.as_mut_ptr(), buf.len() as u32, FILE_NAME_NORMALIZED) } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            return Some(crate::store::plain(PathBuf::from(OsString::from_wide(&buf[..n]))));
        }
        buf.resize(n + 1, 0);
    }
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

pub enum Since {
    Paths(Vec<PathBuf>, Position),
    Unknown,
}

pub fn changes_since(store_dir: &Path, root: &Path) -> Since {
    let Some(saved) = load(store_dir) else {
        why("no saved journal position yet");
        return Since::Unknown;
    };
    let Some((vol, privileged)) = open_volume(root) else { return Since::Unknown };
    let Some(j) = query(&vol) else { return Since::Unknown };
    if j.UsnJournalID != saved.journal || saved.usn < j.FirstUsn || saved.usn > j.NextUsn {
        why("journal was reset or wrapped since the last run");
        return Since::Unknown;
    }
    let end = j.NextUsn;
    let code = if privileged { FSCTL_READ_USN_JOURNAL } else { FSCTL_READ_UNPRIVILEGED_USN_JOURNAL };
    let mut req = READ_USN_JOURNAL_DATA_V0 {
        StartUsn: saved.usn,
        ReasonMask: u32::MAX,
        ReturnOnlyOnClose: 0,
        Timeout: 0,
        BytesToWaitFor: 0,
        UsnJournalID: j.UsnJournalID,
    };
    let mut buf = vec![0u8; 1 << 16];
    let mut seen: HashMap<(u64, OsString), ()> = HashMap::new();
    let mut parents: HashMap<u64, Option<PathBuf>> = HashMap::new();
    let mut out = Vec::new();
    while req.StartUsn < end {
        let mut got = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                vol.0,
                code,
                &req as *const _ as *const _,
                std::mem::size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
                buf.as_mut_ptr() as *mut _,
                buf.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            why(&format!("read journal: {}", std::io::Error::last_os_error()));
            return Since::Unknown;
        }
        let got = got as usize;
        if got < 8 {
            break;
        }
        let next = u64_at(&buf, 0) as i64;
        let mut off = 8;
        while off + 60 <= got {
            let len = u32_at(&buf, off) as usize;
            if len == 0 || off + len > got {
                break;
            }
            if u16_at(&buf, off + 4) == 2 {
                let parent = u64_at(&buf, off + 16);
                let name_len = u16_at(&buf, off + 56) as usize;
                let name_off = u16_at(&buf, off + 58) as usize;
                let start = off + name_off;
                if start + name_len <= off + len {
                    let units: Vec<u16> =
                        buf[start..start + name_len].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    let name = OsString::from_wide(&units);
                    if seen.insert((parent, name.clone()), ()).is_none() {
                        let dir = parents.entry(parent).or_insert_with(|| path_of(&vol, parent)).clone();
                        if let Some(dir) = dir {
                            let full = dir.join(&name);
                            let fs = full.to_string_lossy();
                            let rs = root.to_string_lossy();
                            let f_norm = Path::new(fs.strip_prefix(r"\\?\").unwrap_or(&fs));
                            let r_norm = Path::new(rs.strip_prefix(r"\\?\").unwrap_or(&rs));
                            if f_norm.starts_with(r_norm) {
                                out.push(full);
                            }
                        }
                    }
                }
            }
            off += len;
        }
        if next <= req.StartUsn {
            break;
        }
        req.StartUsn = next;
    }
    Since::Paths(out, Position { journal: j.UsnJournalID, usn: end })
}
