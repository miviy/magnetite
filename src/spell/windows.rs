//! Windows' spell checking API (Windows 8 and later): the language of the
//! user's region settings, its installed dictionaries and the user's own
//! added words. Called through its COM interfaces directly, as
//! `windows-sys` declares only their names.

use std::{ffi::c_void, mem::MaybeUninit, ptr::NonNull};

use windows_sys::core::{GUID, HRESULT, PCWSTR, PWSTR};
use windows_sys::Win32::Globalization::{GetUserDefaultLocaleName, SpellCheckerFactory};
use windows_sys::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};

use super::Checker;

const IID_SPELL_CHECKER_FACTORY: GUID = GUID::from_u128(0x8e018a9d_2415_4677_bf08_794ea61f94bb);
const S_OK: HRESULT = 0;

// The interfaces' function tables, in the order of spellcheck.h. Entries
// Magnetite doesn't call are placeholders of the same size.

#[repr(C)]
struct Unknown {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct FactoryVtbl {
    base: Unknown,
    supported_languages: usize,
    is_supported: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut i32) -> HRESULT,
    create_spell_checker: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct SpellCheckerVtbl {
    base: Unknown,
    language_tag: usize,
    check: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HRESULT,
    suggest: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HRESULT,
    add: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
}

#[repr(C)]
struct EnumSpellingErrorVtbl {
    base: Unknown,
    next: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct EnumStringVtbl {
    base: Unknown,
    next: unsafe extern "system" fn(*mut c_void, u32, *mut PWSTR, *mut u32) -> HRESULT,
}

/// A COM object Magnetite holds a reference to.
type Obj = NonNull<c_void>;

/// Call `f` with a place for a result, and read it only if `f` returned
/// `S_OK`, which promises it was written.
///
/// # Safety
/// `f` must write a `T` there whenever it returns `S_OK`.
unsafe fn out<T>(f: impl FnOnce(*mut T) -> HRESULT) -> Option<T> {
    let mut place = MaybeUninit::<T>::uninit();
    // SAFETY: written, per the caller.
    (f(place.as_mut_ptr()) == S_OK).then(|| unsafe { place.assume_init() })
}

/// An object returned through a pointer to a pointer, when there is one.
///
/// # Safety
/// As for [`out`].
unsafe fn out_obj(f: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Option<Obj> {
    // SAFETY: per the caller.
    unsafe { out(f) }.and_then(NonNull::new)
}

/// The function table of COM object `obj`.
///
/// # Safety
/// `obj` must be a live object whose table starts like `T`.
unsafe fn vtbl<'a, T>(obj: Obj) -> &'a T {
    // SAFETY: a COM object starts with a pointer to its function table.
    unsafe { &**obj.cast::<*const T>().as_ptr() }
}

/// Let go of COM object `obj` (any interface).
///
/// # Safety
/// `obj` must be a live object this code holds a reference to, not used
/// again.
unsafe fn release(obj: Obj) {
    // SAFETY: every interface starts with IUnknown's table.
    unsafe { (vtbl::<Unknown>(obj).release)(obj.as_ptr()) };
}

/// `s` as a NUL-terminated UTF-16 string.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// COM, started on this thread by `load`: each start that succeeds
/// (`S_OK`, or `S_FALSE` when winit already started it for drag and drop)
/// is ended once, when this is dropped. Started in another mode
/// (`RPC_E_CHANGED_MODE`) is still usable but isn't ours to end.
struct Com(bool);

impl Com {
    fn start() -> Self {
        // SAFETY: no pointers but the reserved null.
        Com(unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) } >= 0)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the start that succeeded, on the same thread
            // (the checker is thread-local).
            unsafe { CoUninitialize() };
        }
    }
}

struct WinSpell {
    /// An `ISpellChecker`.
    checker: Obj,
    /// Dropped after `checker` is released.
    _com: Com,
}

pub(super) fn load() -> Option<Box<dyn Checker>> {
    let com = Com::start();
    // SAFETY: plain COM calls; every object made is released below or kept
    // in `WinSpell`, which releases it before COM ends.
    unsafe {
        let factory = out_obj(|p| CoCreateInstance(&SpellCheckerFactory, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_SPELL_CHECKER_FACTORY, p))?;
        let f = vtbl::<FactoryVtbl>(factory);
        let checker = languages().into_iter().find_map(|tag| {
            let tag = wide(&tag);
            let supported = out(|p| (f.is_supported)(factory.as_ptr(), tag.as_ptr(), p))?;
            if supported == 0 {
                return None;
            }
            out_obj(|p| (f.create_spell_checker)(factory.as_ptr(), tag.as_ptr(), p))
        });
        release(factory);
        checker.map(|checker| Box::new(WinSpell { checker, _com: com }) as Box<dyn Checker>)
    }
}

/// Language tags to try: the user's (`en-GB`), its language (`en`), then
/// US English.
fn languages() -> Vec<String> {
    let mut buf = [0u16; 85];
    // SAFETY: the buffer's length is passed with it.
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    let mut tags = Vec::new();
    if n > 1 {
        let tag = String::from_utf16_lossy(&buf[..n as usize - 1]);
        if let Some((lang, _)) = tag.split_once('-') {
            let lang = lang.to_owned();
            tags.push(tag);
            tags.push(lang);
        } else {
            tags.push(tag);
        }
    }
    if !tags.iter().any(|t| t == "en-US") {
        tags.push("en-US".to_owned());
    }
    tags
}

/// A string Windows allocated, read and freed.
///
/// # Safety
/// `p` must be null or a NUL-terminated string from `CoTaskMemAlloc`.
unsafe fn take_string(p: PWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: NUL-terminated, per the caller.
    let len = unsafe { (0..).take_while(|&i| *p.add(i) != 0).count() };
    // SAFETY: `len` units were just read.
    let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) });
    // SAFETY: Windows allocated it for the caller to free.
    unsafe { CoTaskMemFree(p as *const c_void) };
    Some(s)
}

impl Checker for WinSpell {
    fn correct(&mut self, word: &str) -> bool {
        let w = wide(word);
        // SAFETY: a live checker; the enumerator and errors it returns are
        // released here.
        unsafe {
            let check = vtbl::<SpellCheckerVtbl>(self.checker).check;
            let Some(errors) = out_obj(|p| check(self.checker.as_ptr(), w.as_ptr(), p)) else {
                // Windows couldn't tell. Never mark a word for that.
                return true;
            };
            let next = vtbl::<EnumSpellingErrorVtbl>(errors).next;
            // S_OK with an error: misspelled. S_FALSE: no errors.
            let error = out_obj(|p| next(errors.as_ptr(), p));
            if let Some(error) = error {
                release(error);
            }
            release(errors);
            error.is_none()
        }
    }

    fn suggest(&mut self, word: &str) -> Vec<String> {
        let w = wide(word);
        let mut found = Vec::new();
        // SAFETY: as in `correct`; each string is freed by `take_string`.
        unsafe {
            let suggest = vtbl::<SpellCheckerVtbl>(self.checker).suggest;
            // S_FALSE (the word is right) gives a list too; never asked then.
            let Some(list) = out_obj(|p| suggest(self.checker.as_ptr(), w.as_ptr(), p)) else { return found };
            let next = vtbl::<EnumStringVtbl>(list).next;
            // S_OK: one string was fetched. S_FALSE: the list is done.
            while let Some(s) = out(|p| next(list.as_ptr(), 1, p, std::ptr::null_mut())) {
                found.extend(take_string(s));
                if found.len() >= 2 * super::MAX_SUGGESTIONS {
                    break;
                }
            }
            release(list);
        }
        found
    }

    fn learn(&mut self, word: &str) -> bool {
        let w = wide(word);
        // SAFETY: a live checker and a NUL-terminated word.
        unsafe { (vtbl::<SpellCheckerVtbl>(self.checker).add)(self.checker.as_ptr(), w.as_ptr()) == S_OK }
    }
}

impl Drop for WinSpell {
    fn drop(&mut self) {
        // SAFETY: the checker made in `load`, released once, before `_com`
        // (a field, so dropped after this) ends COM.
        unsafe { release(self.checker) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_checks_and_suggests() {
        let Some(mut checker) = load() else {
            eprintln!("skipped: no spell checker for {:?}", languages());
            return;
        };
        if !checker.correct("hello") {
            eprintln!("skipped: the spell checker's language isn't English");
            return;
        }
        assert!(!checker.correct("recieve"));
        let guesses = checker.suggest("recieve");
        eprintln!("Windows suggests {guesses:?} for \"recieve\"");
        assert!(guesses.iter().any(|s| s == "receive"), "{guesses:?}");
    }
}
