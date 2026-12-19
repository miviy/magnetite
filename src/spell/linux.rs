//! Enchant, the spell checking library GNOME and KDE apps share, loaded at
//! run time so Magnetite runs (without spell checking) where it isn't
//! installed. It reads the user's Hunspell (or other) dictionaries and
//! keeps their personal word list.

use std::ffi::{c_char, c_int, c_void, CStr, CString};

use super::Checker;

type Init = unsafe extern "C" fn() -> *mut c_void;
type FreeBroker = unsafe extern "C" fn(*mut c_void);
type RequestDict = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
type FreeDict = unsafe extern "C" fn(*mut c_void, *mut c_void);
type Check = unsafe extern "C" fn(*mut c_void, *const c_char, isize) -> c_int;
type Suggest = unsafe extern "C" fn(*mut c_void, *const c_char, isize, *mut usize) -> *mut *mut c_char;
type FreeList = unsafe extern "C" fn(*mut c_void, *mut *mut c_char);
type Add = unsafe extern "C" fn(*mut c_void, *const c_char, isize);

struct Enchant {
    lib: *mut c_void,
    broker: *mut c_void,
    dict: *mut c_void,
    free_broker: FreeBroker,
    free_dict: FreeDict,
    check: Check,
    suggest: Suggest,
    free_list: FreeList,
    add: Option<Add>,
}

/// A symbol of `lib`, as a function of type `F`.
///
/// # Safety
/// `F` must be the symbol's real type.
unsafe fn symbol<F: Copy>(lib: *mut c_void, name: &CStr) -> Option<F> {
    // SAFETY: `lib` is a live handle from dlopen and `name` ends in NUL.
    let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
    // SAFETY: the caller names the type; a function pointer is pointer sized.
    (!p.is_null()).then(|| unsafe { std::mem::transmute_copy::<*mut c_void, F>(&p) })
}

pub(super) fn load() -> Option<Box<dyn Checker>> {
    let lib = ["libenchant-2.so.2", "libenchant-2.so"].into_iter().find_map(|name| {
        let name = CString::new(name).ok()?;
        // SAFETY: a library name; RTLD_LOCAL keeps its symbols to itself.
        let lib = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        (!lib.is_null()).then_some(lib)
    })?;
    // SAFETY: the types are Enchant 2's (enchant.h); `lib` stays open while
    // they are used and is closed by Drop.
    let found = unsafe {
        (|| {
            Some((
                symbol::<Init>(lib, c"enchant_broker_init")?,
                symbol::<FreeBroker>(lib, c"enchant_broker_free")?,
                symbol::<RequestDict>(lib, c"enchant_broker_request_dict")?,
                symbol::<FreeDict>(lib, c"enchant_broker_free_dict")?,
                symbol::<Check>(lib, c"enchant_dict_check")?,
                symbol::<Suggest>(lib, c"enchant_dict_suggest")?,
                symbol::<FreeList>(lib, c"enchant_dict_free_string_list")?,
            ))
        })()
    };
    let Some((init, free_broker, request, free_dict, check, suggest, free_list)) = found else {
        // SAFETY: nothing from the library is in use.
        unsafe { libc::dlclose(lib) };
        return None;
    };
    // SAFETY: as above.
    let add = unsafe { symbol::<Add>(lib, c"enchant_dict_add") };
    // SAFETY: Enchant's own constructor.
    let broker = unsafe { init() };
    if broker.is_null() {
        // SAFETY: nothing from the library is in use.
        unsafe { libc::dlclose(lib) };
        return None;
    }
    let dict = languages().into_iter().find_map(|tag| {
        let tag = CString::new(tag).ok()?;
        // SAFETY: a live broker and a NUL-terminated tag.
        let dict = unsafe { request(broker, tag.as_ptr()) };
        (!dict.is_null()).then_some(dict)
    });
    let Some(dict) = dict else {
        // SAFETY: the broker is ours and nothing else uses the library.
        unsafe {
            free_broker(broker);
            libc::dlclose(lib);
        }
        return None;
    };
    Some(Box::new(Enchant { lib, broker, dict, free_broker, free_dict, check, suggest, free_list, add }))
}

/// Dictionary tags to try, the user's language first: `de_DE.UTF-8` from
/// the locale gives `de_DE`, then `de`.
fn languages() -> Vec<String> {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.is_empty() && v != "C" && v != "POSIX" && !v.starts_with("C."));
    tags(locale.as_deref())
}

fn tags(locale: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(locale) = locale {
        let tag = locale.split(['.', '@']).next().unwrap_or("");
        if !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
            out.push(tag.to_owned());
            if let Some((lang, _)) = tag.split_once(['_', '-']) {
                out.push(lang.to_owned());
            }
        }
    }
    for fallback in ["en_US", "en"] {
        if !out.iter().any(|t| t == fallback) {
            out.push(fallback.to_owned());
        }
    }
    out
}

impl Checker for Enchant {
    fn correct(&mut self, word: &str) -> bool {
        // SAFETY: a live dictionary; Enchant reads `len` bytes of UTF-8.
        let r = unsafe { (self.check)(self.dict, word.as_ptr().cast(), word.len() as isize) };
        // Negative: Enchant couldn't tell. Never mark a word for that.
        r <= 0
    }

    fn suggest(&mut self, word: &str) -> Vec<String> {
        let mut n = 0usize;
        // SAFETY: as in `correct`; the list is Enchant's until freed below.
        let list = unsafe { (self.suggest)(self.dict, word.as_ptr().cast(), word.len() as isize, &mut n) };
        if list.is_null() {
            return Vec::new();
        }
        let out = (0..n)
            .filter_map(|i| {
                // SAFETY: `list` holds `n` entries, each NUL-terminated or null.
                let p = unsafe { *list.add(i) };
                // SAFETY: as above.
                (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
            })
            .collect();
        // SAFETY: the list came from this dictionary.
        unsafe { (self.free_list)(self.dict, list) };
        out
    }

    fn learn(&mut self, word: &str) -> bool {
        let Some(add) = self.add else { return false };
        // SAFETY: as in `correct`. Enchant reports no failure.
        unsafe { add(self.dict, word.as_ptr().cast(), word.len() as isize) };
        true
    }
}

impl Drop for Enchant {
    fn drop(&mut self) {
        // SAFETY: each was made by this library and is freed once, before
        // the library is closed.
        unsafe {
            (self.free_dict)(self.broker, self.dict);
            (self.free_broker)(self.broker);
            libc::dlclose(self.lib);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_tags_follow_the_locale_then_english() {
        assert_eq!(tags(Some("de_DE.UTF-8")), ["de_DE", "de", "en_US", "en"]);
        assert_eq!(tags(Some("fr_CA@euro")), ["fr_CA", "fr", "en_US", "en"]);
        assert_eq!(tags(Some("en_US.UTF-8")), ["en_US", "en"]);
        assert_eq!(tags(None), ["en_US", "en"]);
        // Nothing odd goes into a dictionary request.
        assert_eq!(tags(Some("../../x")), ["en_US", "en"]);
    }

    /// Runs where Enchant and an English dictionary are installed.
    #[test]
    fn enchant_checks_and_suggests_when_installed() {
        let Some(mut checker) = load() else {
            eprintln!("skipped: Enchant or a dictionary isn't installed");
            return;
        };
        if !checker.correct("hello") {
            eprintln!("skipped: the dictionary isn't English");
            return;
        }
        assert!(!checker.correct("recieve"));
        let guesses = checker.suggest("recieve");
        eprintln!("Enchant suggests {guesses:?} for \"recieve\"");
        assert!(guesses.iter().any(|s| s == "receive"), "{guesses:?}");
    }
}
