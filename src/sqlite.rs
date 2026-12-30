//! Tiny read-only SQLite wrapper that uses the SQLite library shipped with Windows
//! (`winsqlite3.dll`). This keeps the application free of a C toolchain dependency.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr;

use libloading::Library;

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;

const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;
#[cfg(test)]
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
#[cfg(test)]
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;

type OpenV2 = unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type PrepareV2 = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    c_int,
    *mut *mut c_void,
    *mut *const c_char,
) -> c_int;
type Step = unsafe extern "C" fn(*mut c_void) -> c_int;
type Finalize = unsafe extern "C" fn(*mut c_void) -> c_int;
type CloseV2 = unsafe extern "C" fn(*mut c_void) -> c_int;
type ErrMsg = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type ColumnCount = unsafe extern "C" fn(*mut c_void) -> c_int;
type ColumnType = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type ColumnInt64 = unsafe extern "C" fn(*mut c_void, c_int) -> i64;
type ColumnText = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char;
type ColumnBlob = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_void;
type ColumnBytes = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;

#[derive(Clone, Copy)]
struct Api {
    open_v2: OpenV2,
    prepare_v2: PrepareV2,
    step: Step,
    finalize: Finalize,
    close_v2: CloseV2,
    errmsg: ErrMsg,
    column_count: ColumnCount,
    column_type: ColumnType,
    column_int64: ColumnInt64,
    column_text: ColumnText,
    column_blob: ColumnBlob,
    column_bytes: ColumnBytes,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl Value {
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Integer(v) => Some(*v),
            Value::Real(v) => Some(*v as i64),
            Value::Text(s) => s.parse().ok(),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Blob(b) => Some(b.as_slice()),
            Value::Text(s) => Some(s.as_bytes()),
            _ => None,
        }
    }
}

pub struct Connection {
    db: *mut c_void,
    api: Api,
    // Keeps winsqlite3.dll loaded for as long as the raw function pointers may be called.
    _lib: Library,
}

impl Drop for Connection {
    fn drop(&mut self) {
        if !self.db.is_null() {
            unsafe {
                (self.api.close_v2)(self.db);
            }
            self.db = ptr::null_mut();
        }
    }
}

impl Connection {
    fn load_api() -> Result<(Library, Api), String> {
        let lib = unsafe { Library::new("winsqlite3.dll") }
            .map_err(|e| format!("Windows SQLite (winsqlite3.dll) is unavailable: {e}"))?;
        unsafe {
            macro_rules! sym {
                ($ty:ty, $name:literal) => {{
                    let s = lib
                        .get::<$ty>(concat!($name, "\0").as_bytes())
                        .map_err(|e| format!("winsqlite3 is missing {}: {e}", $name))?;
                    *s
                }};
            }
            let api = Api {
                open_v2: sym!(OpenV2, "sqlite3_open_v2"),
                prepare_v2: sym!(PrepareV2, "sqlite3_prepare_v2"),
                step: sym!(Step, "sqlite3_step"),
                finalize: sym!(Finalize, "sqlite3_finalize"),
                close_v2: sym!(CloseV2, "sqlite3_close_v2"),
                errmsg: sym!(ErrMsg, "sqlite3_errmsg"),
                column_count: sym!(ColumnCount, "sqlite3_column_count"),
                column_type: sym!(ColumnType, "sqlite3_column_type"),
                column_int64: sym!(ColumnInt64, "sqlite3_column_int64"),
                column_text: sym!(ColumnText, "sqlite3_column_text"),
                column_blob: sym!(ColumnBlob, "sqlite3_column_blob"),
                column_bytes: sym!(ColumnBytes, "sqlite3_column_bytes"),
            };
            Ok((lib, api))
        }
    }

    pub fn open_readonly(path: &std::path::Path) -> Result<Self, String> {
        let (lib, api) = Self::load_api()?;
        let cpath = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| "Database path contains a NUL byte".to_string())?;
        let mut db: *mut c_void = ptr::null_mut();
        let rc = unsafe { (api.open_v2)(cpath.as_ptr(), &mut db, SQLITE_OPEN_READONLY, ptr::null()) };
        if rc != SQLITE_OK {
            let msg = if db.is_null() {
                format!("sqlite open failed with code {rc}")
            } else {
                let s = unsafe { CStr::from_ptr((api.errmsg)(db)) }
                    .to_string_lossy()
                    .to_string();
                unsafe { (api.close_v2)(db) };
                s
            };
            return Err(msg);
        }
        Ok(Self { db, api, _lib: lib })
    }

    #[cfg(test)]
    pub fn open_memory() -> Result<Self, String> {
        let (lib, api) = Self::load_api()?;
        let cpath = CString::new(":memory:").unwrap();
        let mut db: *mut c_void = ptr::null_mut();
        let flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE;
        let rc = unsafe { (api.open_v2)(cpath.as_ptr(), &mut db, flags, ptr::null()) };
        if rc != SQLITE_OK {
            return Err(format!("sqlite open failed with code {rc}"));
        }
        Ok(Self { db, api, _lib: lib })
    }

    fn last_error(&self) -> String {
        unsafe { CStr::from_ptr((self.api.errmsg)(self.db)) }
            .to_string_lossy()
            .to_string()
    }

    pub fn query(&self, sql: &str) -> Result<Vec<Vec<Value>>, String> {
        let csql = CString::new(sql).map_err(|_| "SQL contains a NUL byte".to_string())?;
        let mut stmt: *mut c_void = ptr::null_mut();
        let rc = unsafe {
            (self.api.prepare_v2)(self.db, csql.as_ptr(), -1, &mut stmt, ptr::null_mut())
        };
        if rc != SQLITE_OK {
            return Err(self.last_error());
        }
        if stmt.is_null() {
            return Ok(Vec::new());
        }

        let mut rows = Vec::new();
        let result = (|| -> Result<(), String> {
            loop {
                let step_rc = unsafe { (self.api.step)(stmt) };
                match step_rc {
                    SQLITE_ROW => {
                        let count = unsafe { (self.api.column_count)(stmt) };
                        let mut row = Vec::with_capacity(count.max(0) as usize);
                        for i in 0..count {
                            let ty = unsafe { (self.api.column_type)(stmt, i) };
                            let val = match ty {
                                1 => Value::Integer(unsafe { (self.api.column_int64)(stmt, i) }),
                                2 => {
                                    // FLOAT column: fetch as text is not reliable for reals; use int64 bit path is
                                    // unnecessary for our queries. Parse via sqlite3_column_text fallback.
                                    let ptr = unsafe { (self.api.column_text)(stmt, i) };
                                    let len = unsafe { (self.api.column_bytes)(stmt, i) };
                                    if ptr.is_null() || len <= 0 {
                                        Value::Null
                                    } else {
                                        let bytes = unsafe {
                                            std::slice::from_raw_parts(ptr as *const u8, len as usize)
                                        };
                                        let s = String::from_utf8_lossy(bytes);
                                        Value::Real(s.parse::<f64>().unwrap_or(0.0))
                                    }
                                }
                                3 => {
                                    let ptr = unsafe { (self.api.column_text)(stmt, i) };
                                    let len = unsafe { (self.api.column_bytes)(stmt, i) };
                                    if ptr.is_null() || len < 0 {
                                        Value::Text(String::new())
                                    } else {
                                        let bytes = unsafe {
                                            std::slice::from_raw_parts(ptr as *const u8, len as usize)
                                        };
                                        Value::Text(String::from_utf8_lossy(bytes).into_owned())
                                    }
                                }
                                4 => {
                                    let ptr = unsafe { (self.api.column_blob)(stmt, i) };
                                    let len = unsafe { (self.api.column_bytes)(stmt, i) };
                                    if ptr.is_null() || len <= 0 {
                                        Value::Blob(Vec::new())
                                    } else {
                                        let bytes = unsafe {
                                            std::slice::from_raw_parts(ptr as *const u8, len as usize)
                                        };
                                        Value::Blob(bytes.to_vec())
                                    }
                                }
                                _ => Value::Null,
                            };
                            row.push(val);
                        }
                        rows.push(row);
                    }
                    SQLITE_DONE => break,
                    _ => return Err(self.last_error()),
                }
            }
            Ok(())
        })();

        unsafe {
            (self.api.finalize)(stmt);
        }
        result?;
        Ok(rows)
    }

    pub fn table_columns(&self, table: &str) -> Result<Vec<String>, String> {
        // `table` is only ever a hard-coded identifier from our own importer.
        let rows = self.query(&format!("PRAGMA table_info({table})"))?;
        Ok(rows
            .into_iter()
            .filter_map(|r| r.get(1).and_then(|v| v.as_str()).map(|s| s.to_string()))
            .collect())
    }

    pub fn table_exists(&self, table: &str) -> Result<bool, String> {
        let rows = self.query(&format!(
            "SELECT name FROM sqlite_master WHERE type='table' AND name='{table}' LIMIT 1"
        ))?;
        Ok(!rows.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winsqlite3_works() {
        let c = Connection::open_memory().unwrap();
        let rows = c.query("SELECT 1, 'hello', X'00FF'").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][0], Value::Integer(1));
        assert_eq!(rows[0][1].as_str(), Some("hello"));
        assert_eq!(rows[0][2].as_bytes(), Some(&[0u8, 255u8][..]));
    }
}
