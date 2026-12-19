//! AppKit's spell checker: the languages chosen in System Settings
//! (Keyboard > Text Input), and the words learned in any app.

use objc2::rc::Retained;
use objc2_app_kit::NSSpellChecker;
use objc2_foundation::{NSInteger, NSRange, NSString};

use super::Checker;

struct AppKit {
    checker: Retained<NSSpellChecker>,
    /// Magnetite's own spell document, so its ignored words stay its own.
    tag: NSInteger,
}

pub(super) fn load() -> Option<Box<dyn Checker>> {
    let checker = NSSpellChecker::sharedSpellChecker();
    let tag = NSSpellChecker::uniqueSpellDocumentTag();
    Some(Box::new(AppKit { checker, tag }))
}

impl Checker for AppKit {
    fn correct(&mut self, word: &str) -> bool {
        let s = NSString::from_str(word);
        // SAFETY: a null word count is allowed. No language: the user's
        // choice in System Settings (automatic by default).
        let r = unsafe {
            self.checker.checkSpellingOfString_startingAt_language_wrap_inSpellDocumentWithTag_wordCount(
                &s,
                0,
                None,
                false,
                self.tag,
                std::ptr::null_mut(),
            )
        };
        r.length == 0
    }

    fn suggest(&mut self, word: &str) -> Vec<String> {
        let s = NSString::from_str(word);
        let range = NSRange::new(0, s.length());
        self.checker
            .guessesForWordRange_inString_language_inSpellDocumentWithTag(range, &s, None, self.tag)
            .map(|guesses| guesses.to_vec().iter().map(|g| g.to_string()).collect())
            .unwrap_or_default()
    }

    fn learn(&mut self, word: &str) -> bool {
        let word = NSString::from_str(word);
        self.checker.learnWord(&word);
        self.checker.hasLearnedWord(&word)
    }
}

impl Drop for AppKit {
    fn drop(&mut self) {
        self.checker.closeSpellDocumentWithTag(self.tag);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appkit_checks_and_suggests() {
        let Some(mut checker) = load() else { panic!("AppKit's spell checker is always there") };
        if !checker.correct("hello") {
            eprintln!("skipped: the spell checker's language isn't English");
            return;
        }
        // Some dictionaries know "helo" (a helicopter); nobody spells it "recieve".
        let verdicts: Vec<_> = ["helo", "recieve", "xqzvbnwk"].iter().map(|w| (*w, checker.correct(w))).collect();
        eprintln!("AppKit says (word, correct): {verdicts:?}");
        assert!(!checker.correct("recieve"));
        let guesses = checker.suggest("recieve");
        eprintln!("AppKit suggests {guesses:?} for \"recieve\"");
        assert!(guesses.iter().any(|s| s == "receive"), "{guesses:?}");
    }
}
