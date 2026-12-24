//! The languages code can be coloured in: what each is called and the words,
//! strings and comments it is made of. Only data; `super` reads it.

/// How a string says that its closing mark is part of it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Escape {
    /// `\"`
    Backslash,
    /// `""`
    Twice,
    Never,
}

/// A kind of string.
pub(super) struct Quote {
    pub open: &'static str,
    pub close: &'static str,
    pub escape: Escape,
    /// It goes on over line breaks. One that doesn't ends with its line, so
    /// a lone quote never colours the rest of the code.
    pub lines: bool,
}

const fn quote(mark: &'static str, escape: Escape, lines: bool) -> Quote {
    Quote { open: mark, close: mark, escape, lines }
}

const DOUBLE: Quote = quote("\"", Escape::Backslash, false);
const SINGLE: Quote = quote("'", Escape::Backslash, false);
const DOUBLE_LINES: Quote = quote("\"", Escape::Backslash, true);
const SINGLE_LINES: Quote = quote("'", Escape::Backslash, true);
const DOUBLE_3: Quote = quote("\"\"\"", Escape::Backslash, true);
const SINGLE_3: Quote = quote("'''", Escape::Backslash, true);
const BACKTICK: Quote = quote("`", Escape::Backslash, true);

// What else a language does with its punctuation.
/// Words count in any case (`SELECT`, `select`).
pub(super) const ANY_CASE: u32 = 1;
/// A name with a capital is a type.
pub(super) const CAPITALS: u32 = 1 << 1;
/// `@name` is a decorator or annotation.
pub(super) const AT: u32 = 1 << 2;
/// `#name` first on a line is a directive (`#include`).
pub(super) const DIRECTIVES: u32 = 1 << 3;
/// `r#"raw"#` strings, `macros!` and `#[attributes]`.
pub(super) const RUST: u32 = 1 << 4;
/// `$name` is a variable.
pub(super) const DOLLAR: u32 = 1 << 5;
/// A string before a colon is a key.
pub(super) const KEYS: u32 = 1 << 6;
/// `/patterns/`.
pub(super) const REGEX: u32 = 1 << 7;
/// `<tags>` in the code.
pub(super) const TAGS: u32 = 1 << 8;
/// `'a'` is a character and `'a` a name (a lifetime, a type variable).
pub(super) const TICK: u32 = 1 << 9;
/// `'` right after a name or bracket is an operator.
pub(super) const TRANSPOSE: u32 = 1 << 10;
/// Names may hold `'`.
pub(super) const PRIMES: u32 = 1 << 11;
/// Names may hold `-`.
pub(super) const DASHES: u32 = 1 << 12;
/// Names may end in `?` or `!`.
pub(super) const MARKS: u32 = 1 << 13;
/// `:name` is a symbol.
pub(super) const SYMBOLS: u32 = 1 << 14;
/// The first name after `(` is what is called, and nothing else is.
pub(super) const LISP: u32 = 1 << 15;
/// Functions are called without brackets, so a name before one says nothing.
pub(super) const NO_CALLS: u32 = 1 << 16;
/// Letters right before a quote belong to the string (`f"{x}"`).
pub(super) const PREFIXES: u32 = 1 << 17;
/// `$"..."` and `@"..."` strings.
pub(super) const CSHARP: u32 = 1 << 18;
/// `1'000`.
pub(super) const DIGIT_TICKS: u32 = 1 << 19;

/// A language made of words, strings, numbers and comments.
pub(super) struct Grammar {
    /// What starts a comment that ends with its line.
    pub line: &'static [&'static str],
    pub block: &'static [(&'static str, &'static str)],
    /// Block comments can hold others.
    pub nested: bool,
    /// Longest opening mark first.
    pub strings: &'static [Quote],
    /// Words, separated by spaces.
    pub keywords: &'static str,
    pub types: &'static str,
    /// Values with a name (`true`, `None`), coloured like numbers.
    pub values: &'static str,
    pub flags: u32,
}

const NONE: Grammar =
    Grammar { line: &[], block: &[], nested: false, strings: &[DOUBLE, SINGLE], keywords: "", types: "", values: "", flags: 0 };

/// Comments as in C, which many languages took over.
const C_LIKE: Grammar = Grammar { line: &["//"], block: &[("/*", "*/")], ..NONE };

pub(super) enum Lexer {
    Words(Grammar),
    /// Commands; with `true`, only on the lines that start with a prompt.
    Shell(bool),
    /// HTML and XML, with the scripts and styles in them.
    Markup,
    Css,
    Yaml,
    /// `[sections]` and `key = value` lines.
    Config,
    Markdown,
    Diff,
    Latex,
    Make,
    Docker,
}

/// A language the picker offers.
pub(crate) struct Language {
    /// Written after a code block's fence; what other apps call it too.
    pub id: &'static str,
    pub name: &'static str,
    /// Other names it goes by after a fence, file extensions included.
    pub(super) names: &'static [&'static str],
    /// One level of indentation, as most code in it is written.
    pub indent: &'static str,
    pub(super) lexer: Lexer,
}

impl PartialEq for Language {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl std::fmt::Debug for Language {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.id)
    }
}

const S2: &str = "  ";
const S4: &str = "    ";
const TAB: &str = "\t";

const JS_KEYWORDS: &str = "as async await break case catch class const continue debugger default delete do else export extends finally for from function get if import in instanceof let new of return set static super switch this throw try typeof var void while with yield";
const JS_TYPES: &str = "Array Boolean Date Error JSON Map Math Number Object Promise RegExp Set String Symbol console document window";
const JS_VALUES: &str = "Infinity NaN false null true undefined";
const TS_KEYWORDS: &str = "abstract as asserts async await break case catch class const continue debugger declare default delete do else enum export extends finally for from function get if implements import in infer instanceof interface is keyof let module namespace new of override private protected public readonly return satisfies set static super switch this throw try type typeof var void while with yield";
const TS_TYPES: &str = "Array Boolean Date Error JSON Map Math Number Object Partial Pick Promise Record RegExp Set String Symbol any bigint boolean console document never number object string symbol unknown window";
const JS_STRINGS: &[Quote] = &[DOUBLE, SINGLE, BACKTICK];

/// Comments, strings and words of JavaScript; `super` also reads the scripts
/// in a web page with them.
const JAVASCRIPT: Grammar = Grammar {
    strings: JS_STRINGS,
    keywords: JS_KEYWORDS,
    types: JS_TYPES,
    values: JS_VALUES,
    flags: CAPITALS | AT | REGEX | TAGS,
    ..C_LIKE
};
const TYPESCRIPT: Grammar = Grammar { keywords: TS_KEYWORDS, types: TS_TYPES, flags: CAPITALS | AT | REGEX, ..JAVASCRIPT };

const C_KEYWORDS: &str = "alignas alignof asm auto break case const constexpr continue default do else enum extern for goto if inline register restrict return sizeof static static_assert struct switch thread_local typedef typeof union volatile while";
const C_TYPES: &str = "FILE bool char double float int int16_t int32_t int64_t int8_t intptr_t long ptrdiff_t short signed size_t ssize_t uint16_t uint32_t uint64_t uint8_t uintptr_t unsigned void wchar_t";

/// By name, the order the picker shows them in after plain text.
pub(super) const LANGUAGES: &[Language] = &[
    Language {
        id: "c",
        name: "C",
        names: &["h"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            keywords: C_KEYWORDS,
            types: C_TYPES,
            values: "NULL false nullptr stderr stdin stdout true",
            flags: DIRECTIVES | PREFIXES | DIGIT_TICKS,
            ..C_LIKE
        }),
    },
    Language {
        id: "cpp",
        name: "C++",
        names: &["c++", "cc", "cxx", "hpp", "hh", "hxx", "ino", "arduino"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            keywords: "alignas alignof and asm auto break case catch class co_await co_return co_yield concept const const_cast consteval constexpr constinit continue decltype default delete do dynamic_cast else enum explicit export extern final for friend goto if import inline module mutable namespace new noexcept not operator or override private protected public register reinterpret_cast requires return sizeof static static_assert static_cast struct switch template this thread_local throw try typedef typeid typename union using virtual volatile while xor",
            types: "FILE array bool char char16_t char32_t char8_t deque double float function int int16_t int32_t int64_t int8_t long map optional pair queue set shared_ptr short signed size_t span stack std string string_view tuple uint16_t uint32_t uint64_t uint8_t unique_ptr unordered_map unordered_set unsigned variant vector void wchar_t",
            values: "NULL cerr cin cout endl false nullptr true",
            flags: DIRECTIVES | PREFIXES | DIGIT_TICKS | CAPITALS,
            ..C_LIKE
        }),
    },
    Language {
        id: "csharp",
        name: "C#",
        names: &["c#", "cs", "dotnet"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            keywords: "abstract as async await base break case catch checked class const continue default delegate do else enum event explicit extern finally fixed for foreach get goto if implicit in init interface internal is lock namespace new operator out override params partial private protected public readonly record ref required return sealed set sizeof stackalloc static struct switch this throw try typeof unchecked unsafe using var virtual volatile when where while with yield",
            types: "bool byte char decimal double dynamic float int long nint nuint object sbyte short string uint ulong ushort void",
            values: "false null true",
            flags: DIRECTIVES | CAPITALS | CSHARP,
            ..C_LIKE
        }),
    },
    Language {
        id: "clojure",
        name: "Clojure",
        names: &["clj", "cljs", "cljc", "edn"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            line: &[";"],
            strings: &[DOUBLE_LINES],
            keywords: "and case catch comment cond cond-> cond->> condp cons def definline definterface defmacro defmethod defmulti defn defn- defonce defprotocol defrecord defstruct deftype delay do doseq dosync dotimes extend-protocol extend-type fn for future if if-let if-not if-some import let letfn lazy-seq locking loop new ns or quote recur reify require throw try use var when when-first when-let when-not when-some while with-open",
            values: "false nil true",
            flags: LISP | DASHES | MARKS | SYMBOLS,
            ..NONE
        }),
    },
    Language { id: "css", name: "CSS", names: &[], indent: S2, lexer: Lexer::Css },
    Language {
        id: "dart",
        name: "Dart",
        names: &["flutter"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            strings: &[DOUBLE_3, SINGLE_3, DOUBLE, SINGLE],
            keywords: "abstract as assert async await base break case catch class const continue covariant default deferred do else enum export extends extension external factory final finally for get hide if implements import in interface is late library mixin new on operator part required rethrow return sealed set show static super switch sync this throw try typedef var when while with yield",
            types: "BigInt DateTime Duration Future Iterable List Map Never Object Set Stream String bool double dynamic int num void",
            values: "false null true",
            flags: CAPITALS | AT | PREFIXES,
            ..C_LIKE
        }),
    },
    Language { id: "diff", name: "Diff", names: &["patch"], indent: S2, lexer: Lexer::Diff },
    Language { id: "dockerfile", name: "Dockerfile", names: &["docker", "containerfile"], indent: S4, lexer: Lexer::Docker },
    Language {
        id: "elixir",
        name: "Elixir",
        names: &["ex", "exs"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            line: &["#"],
            strings: &[DOUBLE_3, SINGLE_3, DOUBLE_LINES, SINGLE],
            keywords: "after alias and case catch cond def defdelegate defexception defguard defimpl defmacro defmacrop defmodule defoverridable defp defprotocol defstruct do else end fn for if import in not or quote raise receive require rescue super throw try unless unquote use when with",
            values: "false nil true",
            flags: CAPITALS | AT | MARKS | SYMBOLS,
            ..NONE
        }),
    },
    Language {
        id: "fsharp",
        name: "F#",
        names: &["f#", "fs", "fsx"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            block: &[("(*", "*)")],
            strings: &[DOUBLE_3, DOUBLE_LINES],
            keywords: "abstract and as assert base begin class default delegate do done downcast downto elif else end exception extern finally fixed for fun function global if in inherit inline interface internal lazy let match member module mutable namespace new not of open or override private public rec return select static struct then to try type upcast use val void when while with yield",
            types: "bool byte char decimal double float int int64 list obj option seq string unit",
            values: "false null true",
            flags: CAPITALS | TICK | PRIMES | NO_CALLS,
            ..C_LIKE
        }),
    },
    Language {
        id: "go",
        name: "Go",
        names: &["golang"],
        indent: TAB,
        lexer: Lexer::Words(Grammar {
            strings: &[DOUBLE, SINGLE, quote("`", Escape::Never, true)],
            keywords: "break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var",
            types: "any bool byte comparable complex128 complex64 error float32 float64 int int16 int32 int64 int8 rune string uint uint16 uint32 uint64 uint8 uintptr",
            values: "false iota nil true",
            ..C_LIKE
        }),
    },
    Language {
        id: "graphql",
        name: "GraphQL",
        names: &["gql"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            line: &["#"],
            strings: &[DOUBLE_3, DOUBLE],
            keywords: "directive enum extend fragment implements input interface mutation on query repeatable scalar schema subscription type union",
            types: "Boolean Float ID Int String",
            values: "false null true",
            flags: CAPITALS | AT | DOLLAR,
            ..NONE
        }),
    },
    Language {
        id: "groovy",
        name: "Groovy",
        names: &["gradle", "jenkinsfile"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            strings: &[DOUBLE_3, SINGLE_3, DOUBLE, SINGLE],
            keywords: "abstract as assert break case catch class const continue def default do else enum extends final finally for goto if implements import in instanceof interface native new package private protected public return static super switch synchronized this throw throws trait transient try var void volatile while",
            types: "boolean byte char double float int long short String",
            values: "false null true",
            flags: CAPITALS | AT,
            ..C_LIKE
        }),
    },
    Language {
        id: "haskell",
        name: "Haskell",
        names: &["hs"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            line: &["--"],
            block: &[("{-", "-}")],
            nested: true,
            strings: &[DOUBLE],
            keywords: "as case class data default deriving do else family forall foreign hiding if import in infix infixl infixr instance let mdo module newtype of pattern proc qualified rec then type where",
            values: "False True",
            flags: CAPITALS | TICK | PRIMES | NO_CALLS,
            ..NONE
        }),
    },
    Language { id: "html", name: "HTML", names: &["htm", "xhtml", "vue", "svelte", "handlebars", "hbs"], indent: S2, lexer: Lexer::Markup },
    Language { id: "ini", name: "INI", names: &["cfg", "conf", "config", "properties", "env", "dotenv", "editorconfig"], indent: S4, lexer: Lexer::Config },
    Language {
        id: "java",
        name: "Java",
        names: &["jsp"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            strings: &[DOUBLE_3, DOUBLE, SINGLE],
            keywords: "abstract assert break case catch class const continue default do else enum extends final finally for goto if implements import instanceof interface native new non-sealed package permits private protected public record return sealed static strictfp super switch synchronized this throw throws transient try var volatile when while yield",
            types: "boolean byte char double float int long short void",
            values: "false null true",
            flags: CAPITALS | AT,
            ..C_LIKE
        }),
    },
    Language { id: "javascript", name: "JavaScript", names: &["js", "mjs", "cjs", "node"], indent: S2, lexer: Lexer::Words(JAVASCRIPT) },
    Language {
        id: "json",
        name: "JSON",
        names: &["jsonc", "json5", "jsonl", "ndjson", "geojson", "ipynb"],
        indent: S2,
        lexer: Lexer::Words(Grammar { values: "false null true", flags: KEYS, ..C_LIKE }),
    },
    Language { id: "jsx", name: "JSX", names: &["react"], indent: S2, lexer: Lexer::Words(JAVASCRIPT) },
    Language {
        id: "julia",
        name: "Julia",
        names: &["jl"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            line: &["#"],
            block: &[("#=", "=#")],
            nested: true,
            strings: &[DOUBLE_3, DOUBLE, BACKTICK],
            keywords: "abstract baremodule begin break catch const continue do else elseif end export finally for function global if import in isa let local macro module mutable primitive quote return struct try type using where while",
            values: "Inf NaN false missing nothing pi true",
            flags: CAPITALS | AT | TICK | TRANSPOSE | MARKS | PREFIXES,
            ..NONE
        }),
    },
    Language {
        id: "kotlin",
        name: "Kotlin",
        names: &["kt", "kts"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            nested: true,
            strings: &[quote("\"\"\"", Escape::Never, true), DOUBLE, SINGLE],
            keywords: "abstract actual annotation as break by catch class companion const constructor continue crossinline data delegate do else enum expect external final finally for fun get if import in infix init inline inner interface internal is lateinit noinline object open operator out override package private protected public reified return sealed set super suspend tailrec this throw try typealias typeof val value var vararg when where while",
            values: "false it null true",
            flags: CAPITALS | AT,
            ..C_LIKE
        }),
    },
    Language { id: "latex", name: "LaTeX", names: &["tex", "bibtex", "bib", "sty", "cls"], indent: S2, lexer: Lexer::Latex },
    Language {
        id: "lisp",
        name: "Lisp",
        names: &["commonlisp", "common-lisp", "cl", "el", "elisp", "emacs-lisp", "scheme", "scm", "racket", "rkt"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            line: &[";"],
            block: &[("#|", "|#")],
            nested: true,
            strings: &[DOUBLE_LINES],
            keywords: "and begin call/cc case cond declare define define-record-type define-syntax defclass defconstant defgeneric defmacro defmethod defpackage defparameter defstruct defun defvar delay do dolist dotimes else eval-when flet if in-package labels lambda let let* let-values letrec loop macrolet or otherwise prog1 prog2 progn provide quasiquote quote require return return-from set! setf setq syntax-rules the unless unquote unwind-protect when",
            values: "nil t",
            flags: LISP | DASHES | MARKS | SYMBOLS | ANY_CASE,
            ..NONE
        }),
    },
    Language {
        id: "lua",
        name: "Lua",
        names: &["luau"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            line: &["--"],
            block: &[("--[[", "]]"), ("--[=[", "]=]")],
            strings: &[DOUBLE, SINGLE, Quote { open: "[[", close: "]]", escape: Escape::Never, lines: true }],
            keywords: "and break do else elseif end for function goto if in local not or repeat return then until while",
            values: "false nil self true",
            ..NONE
        }),
    },
    Language { id: "makefile", name: "Makefile", names: &["make", "mk", "gnumakefile"], indent: TAB, lexer: Lexer::Make },
    Language { id: "markdown", name: "Markdown", names: &["md", "mdx", "mdown"], indent: S2, lexer: Lexer::Markdown },
    Language {
        id: "matlab",
        name: "MATLAB",
        names: &["octave", "m"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            line: &["%", "..."],
            block: &[("%{", "%}")],
            strings: &[quote("\"", Escape::Twice, false), quote("'", Escape::Twice, false)],
            keywords: "break case catch classdef continue else elseif end enumeration events for function global if methods otherwise parfor persistent properties return spmd switch try while",
            types: "cell char double int16 int32 int64 int8 logical single string struct table uint16 uint32 uint64 uint8",
            values: "Inf NaN eps false inf nan pi true",
            flags: TRANSPOSE,
            ..NONE
        }),
    },
    Language {
        id: "objectivec",
        name: "Objective-C",
        names: &["objective-c", "objc", "obj-c", "mm"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            keywords: "atomic auto break case const continue copy default do else enum extern for goto if in inline nonatomic readonly readwrite register return self sizeof static strong struct super switch typedef union volatile weak while",
            types: "BOOL CGFloat NSInteger NSUInteger SEL bool char double float id instancetype int long short signed unsigned void",
            values: "NO NULL YES false nil true",
            flags: DIRECTIVES | AT | CAPITALS,
            ..C_LIKE
        }),
    },
    Language {
        id: "ocaml",
        name: "OCaml",
        names: &["ml", "mli", "reason"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            block: &[("(*", "*)")],
            nested: true,
            strings: &[DOUBLE_LINES],
            keywords: "and as assert begin class constraint do done downto else end exception external for fun function functor if in include inherit initializer lazy let match method module mutable new nonrec object of open or private rec sig struct then to try type val virtual when while with",
            types: "array bool bytes char exn float int int32 int64 list option ref string unit",
            values: "false true",
            flags: CAPITALS | TICK | PRIMES | NO_CALLS,
            ..NONE
        }),
    },
    Language {
        id: "perl",
        name: "Perl",
        names: &["pl", "pm"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            line: &["#"],
            strings: &[DOUBLE_LINES, SINGLE_LINES, BACKTICK],
            keywords: "and cmp die do each else elsif eq eval for foreach ge given goto gt if keys last le lt my ne next no not or our package print printf push redo ref require return say shift sort sub undef unless unshift until use values when while x xor",
            flags: DOLLAR | REGEX,
            ..NONE
        }),
    },
    Language {
        id: "php",
        name: "PHP",
        names: &["phtml", "php3", "php8", "laravel"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            line: &["//", "#"],
            strings: &[DOUBLE_LINES, SINGLE_LINES, BACKTICK],
            keywords: "abstract and as break callable case catch class clone const continue declare default do echo else elseif empty enddeclare endfor endforeach endif endswitch endwhile enum extends final finally fn for foreach function global goto if implements include include_once instanceof insteadof interface isset list match namespace new or parent php print private protected public readonly require require_once return self static switch throw trait try unset use var while xor yield",
            types: "array bool float int iterable mixed never object string void",
            values: "false null true",
            flags: CAPITALS | DOLLAR | ANY_CASE,
            ..C_LIKE
        }),
    },
    Language {
        id: "powershell",
        name: "PowerShell",
        names: &["ps1", "pwsh", "ps", "psm1", "psd1"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            line: &["#"],
            block: &[("<#", "#>")],
            strings: &[
                Quote { open: "@\"", close: "\"@", escape: Escape::Never, lines: true },
                Quote { open: "@'", close: "'@", escape: Escape::Never, lines: true },
                quote("\"", Escape::Twice, true),
                quote("'", Escape::Twice, true),
            ],
            keywords: "begin break catch class continue data do dynamicparam else elseif end enum exit filter finally for foreach from function hidden if in param process return static switch throw trap try until using var while",
            types: "array bool byte char datetime decimal double float guid hashtable int int32 int64 long object psobject pscustomobject regex string switch xml",
            flags: DOLLAR | ANY_CASE | DASHES,
            ..NONE
        }),
    },
    Language {
        id: "protobuf",
        name: "Protocol Buffers",
        names: &["proto", "proto3"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            keywords: "enum extend extensions import map message oneof option optional package public repeated required reserved returns rpc service stream syntax to weak",
            types: "bool bytes double fixed32 fixed64 float int32 int64 sfixed32 sfixed64 sint32 sint64 string uint32 uint64",
            values: "false true",
            flags: CAPITALS,
            ..C_LIKE
        }),
    },
    Language {
        id: "python",
        name: "Python",
        names: &["py", "py3", "python3", "pyw", "pyi", "pycon", "sage"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            line: &["#"],
            strings: &[DOUBLE_3, SINGLE_3, DOUBLE, SINGLE],
            keywords: "and as assert async await break case class continue def del elif else except finally for from global if import in is lambda match nonlocal not or pass raise return try type while with yield",
            types: "bool bytearray bytes complex dict float frozenset int list object set str tuple",
            values: "Ellipsis False None NotImplemented True cls self",
            flags: CAPITALS | AT | PREFIXES,
            ..NONE
        }),
    },
    Language {
        id: "r",
        name: "R",
        names: &["rscript", "rmd"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            line: &["#"],
            strings: &[DOUBLE_LINES, SINGLE_LINES, BACKTICK],
            keywords: "break else for function if in library next repeat require return while",
            values: "FALSE Inf NA NULL NaN TRUE",
            ..NONE
        }),
    },
    Language {
        id: "ruby",
        name: "Ruby",
        names: &["rb", "rake", "gemfile", "irb", "erb"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            line: &["#"],
            block: &[("=begin", "=end")],
            strings: &[DOUBLE_LINES, SINGLE_LINES, BACKTICK],
            keywords: "BEGIN END alias and attr_accessor attr_reader attr_writer begin break case class def defined? do else elsif end ensure extend for if in include loop module next not or prepend private protected public raise redo require require_relative rescue retry return super then undef unless until when while yield",
            values: "__FILE__ __LINE__ false nil self true",
            flags: CAPITALS | REGEX | MARKS | SYMBOLS,
            ..NONE
        }),
    },
    Language {
        id: "rust",
        name: "Rust",
        names: &["rs"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            nested: true,
            strings: &[DOUBLE_LINES],
            keywords: "as async await break const continue crate dyn else enum extern fn for gen if impl in let loop macro_rules match mod move mut pub ref return static struct super trait type union unsafe use where while yield",
            types: "bool char f32 f64 i128 i16 i32 i64 i8 isize str u128 u16 u32 u64 u8 usize",
            values: "false self true",
            flags: CAPITALS | RUST | TICK | PREFIXES,
            ..C_LIKE
        }),
    },
    Language {
        id: "scala",
        name: "Scala",
        names: &["sc", "sbt"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            nested: true,
            strings: &[quote("\"\"\"", Escape::Never, true), DOUBLE],
            keywords: "abstract case catch class def derives do else end enum export extends extension final finally for forSome given if implicit import inline lazy match new object opaque open override package private protected return sealed super then this throw trait transparent try type using val var while with yield",
            values: "false null true",
            flags: CAPITALS | AT | TICK | PREFIXES,
            ..C_LIKE
        }),
    },
    Language { id: "scss", name: "SCSS", names: &["sass", "less", "stylus", "styl"], indent: S2, lexer: Lexer::Css },
    Language {
        id: "bash",
        name: "Shell",
        names: &["sh", "shell", "zsh", "fish", "ksh", "command", "terminal"],
        indent: S2,
        lexer: Lexer::Shell(false),
    },
    Language {
        id: "sql",
        name: "SQL",
        names: &["mysql", "postgresql", "postgres", "psql", "plsql", "tsql", "sqlite", "mariadb"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            line: &["--"],
            block: &[("/*", "*/")],
            strings: &[quote("'", Escape::Twice, true), quote("\"", Escape::Twice, false), quote("`", Escape::Twice, false)],
            keywords: "add after all alter analyze and any as asc autoincrement auto_increment before begin between by cascade case check collate column commit constraint create cross cube current database declare default delete desc describe distinct do drop each else end escape except exclude execute exists explain fetch filter first following for foreign from full function generated grant group grouping having if ignore ilike in index inner insert instead intersect into is isnull join key language last lateral left like limit lock materialized merge natural no not notnull nulls of offset on only or order outer over partition preceding primary procedure range recursive references release rename replace restrict return returning returns revoke right rollback rollup row rows savepoint schema select sequence set similar some start table temp temporary then ties to transaction trigger truncate unbounded union unique unlock update use using vacuum values view when where window with within without",
            types: "bigint binary bit blob boolean bytea char clob date datetime decimal double enum float int integer interval json jsonb money numeric nvarchar precision real serial smallint text time timestamp timestamptz tinyint uuid varbinary varchar xml",
            values: "false null true",
            flags: ANY_CASE,
            ..NONE
        }),
    },
    Language {
        id: "swift",
        name: "Swift",
        names: &["swiftui"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            nested: true,
            strings: &[DOUBLE_3, DOUBLE],
            keywords: "actor any as associatedtype async await break case catch class continue convenience default defer deinit do dynamic else enum extension fallthrough fileprivate final for func get guard if import in indirect infix init inout internal is isolated lazy let mutating nonisolated nonmutating open operator optional override postfix precedencegroup prefix private protocol public repeat required rethrows return set some static struct subscript super switch throw throws try typealias unowned var weak where while willSet didSet",
            values: "false nil self true",
            flags: CAPITALS | AT | DIRECTIVES,
            ..C_LIKE
        }),
    },
    Language { id: "console", name: "Terminal session", names: &["shell-session", "sh-session", "shellsession", "bash-session"], indent: S2, lexer: Lexer::Shell(true) },
    Language {
        id: "terraform",
        name: "Terraform",
        names: &["hcl", "tf", "tfvars", "nomad"],
        indent: S2,
        lexer: Lexer::Words(Grammar {
            line: &["#", "//"],
            block: &[("/*", "*/")],
            strings: &[DOUBLE],
            keywords: "data dynamic else endfor endif for for_each if in locals module moved output provider provisioner resource terraform variable",
            types: "any bool list map number object set string tuple",
            values: "false null true",
            flags: DASHES,
            ..NONE
        }),
    },
    Language { id: "toml", name: "TOML", names: &["lock"], indent: S4, lexer: Lexer::Config },
    Language {
        id: "tsx",
        name: "TSX",
        names: &[],
        indent: S2,
        lexer: Lexer::Words(Grammar { flags: CAPITALS | AT | REGEX | TAGS, ..TYPESCRIPT }),
    },
    Language { id: "typescript", name: "TypeScript", names: &["ts", "mts", "cts", "deno"], indent: S2, lexer: Lexer::Words(TYPESCRIPT) },
    Language {
        id: "vb",
        name: "Visual Basic",
        names: &["vbnet", "vb.net", "vba", "visualbasic", "vbscript", "vbs", "bas"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            line: &["'"],
            strings: &[quote("\"", Escape::Twice, false)],
            keywords: "addhandler and andalso as byref byval call case catch class const continue dim do each else elseif end enum erase exit finally for friend function get global goto handles if implements imports in inherits interface is let lib like loop me mod module mustinherit mustoverride mybase namespace new next not on operator option optional or orelse overrides paramarray partial private property protected public raiseevent readonly redim rem resume return select set shadows shared static step stop structure sub synclock then throw to try typeof until using wend when while with withevents xor",
            types: "boolean byte char date decimal double integer long object sbyte short single string uinteger ulong ushort variant",
            values: "false nothing null true",
            flags: ANY_CASE,
            ..NONE
        }),
    },
    Language { id: "xml", name: "XML", names: &["svg", "xsd", "xsl", "xslt", "plist", "rss", "atom", "xaml", "csproj"], indent: S2, lexer: Lexer::Markup },
    Language { id: "yaml", name: "YAML", names: &["yml"], indent: S2, lexer: Lexer::Yaml },
    Language {
        id: "zig",
        name: "Zig",
        names: &["zon"],
        indent: S4,
        lexer: Lexer::Words(Grammar {
            line: &["//"],
            keywords: "addrspace align allowzero and anyframe anytype asm async await break callconv catch comptime const continue defer else enum errdefer error export extern fn for if inline linksection noalias noinline nosuspend opaque or orelse packed pub resume return struct suspend switch test threadlocal try union unreachable usingnamespace var volatile while",
            types: "anyerror anyopaque bool c_int comptime_float comptime_int f16 f32 f64 i16 i32 i64 i8 isize noreturn type u16 u32 u64 u8 usize void",
            values: "false null true undefined",
            flags: AT | CAPITALS,
            ..NONE
        }),
    },
];
