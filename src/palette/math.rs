//! Quick answers: arithmetic, percentages, unit conversions and dates.
//!
//! Everything is worked out here, offline. Text that isn't wholly a sum, a
//! conversion or a question about dates has no answer, so ordinary searches
//! stay searches. Currencies are left out: their rates would have to come
//! from the internet.

use chrono::{Datelike, Days, Months, NaiveDate, NaiveDateTime};

/// Brackets, signs and powers inside one another; deeper sums have no answer.
const MAX_DEPTH: u32 = 48;
const MAX_CHARS: usize = 200;

#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    /// As shown ("1,234.5 km").
    pub shown: String,
    /// As copied ("1234.5").
    pub copy: String,
    /// The number, for `ans`.
    pub value: Option<f64>,
}

/// What a sum can use besides its own numbers.
pub struct Around {
    pub now: NaiveDateTime,
    pub monday: bool,
    /// The last answer that was used.
    pub ans: Option<f64>,
}

/// The answer to `text`. With `asked` (it was typed after "="), a lone
/// number or name has one too.
pub fn answer(text: &str, asked: bool, around: &Around) -> Option<Answer> {
    if text.len() > MAX_CHARS {
        return None;
    }
    let lower = text.to_lowercase();
    let mut t = lower.trim();
    let mut asked = asked;
    for lead in ["what is ", "what's ", "whats ", "calculate ", "calc ", "compute ", "convert ", "how much is "] {
        if let Some(rest) = t.strip_prefix(lead) {
            t = rest.trim_start();
            break;
        }
    }
    t = t.trim_end_matches(['?', ' ']);
    if let Some(rest) = t.strip_suffix('=') {
        t = rest.trim_end();
        asked = true;
    }
    if t.is_empty() {
        return None;
    }
    dates(t, around).or_else(|| day_sum(t, around)).or_else(|| convert(t, around)).or_else(|| {
        if !asked && looks_like_a_name(t) {
            return None;
        }
        let (value, worked) = sum(t, around.ans)?;
        (worked || asked).then(|| number(value, ""))
    })
}

/// Dates, phone numbers and the like: digits joined by dashes or slashes
/// with nothing between them ("2027-01-15", "555-0100-22", "1/2/27").
fn looks_like_a_name(t: &str) -> bool {
    let joined = |c: char| t.contains(c) && t.split(c).count() > 2 && t.split(c).all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    joined('-') || joined('/')
}

fn number(value: f64, unit: &str) -> Answer {
    let copy = format_number(value);
    let mut shown = grouped(&copy);
    if !unit.is_empty() {
        shown.push(' ');
        shown.push_str(unit);
    }
    Answer { shown, copy, value: Some(value) }
}

/// Up to 12 digits that count, without trailing zeros.
pub fn format_number(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let size = v.abs().log10().floor() as i32;
    if !(-7..15).contains(&size) {
        let s = format!("{v:.9e}");
        let (digits, power) = s.split_once('e').unwrap_or((&s, "0"));
        return format!("{}e{power}", trim_zeros(digits));
    }
    let decimals = (11 - size).clamp(0, 14) as usize;
    let s = trim_zeros(&format!("{v:.decimals$}")).to_owned();
    if s == "-0" { "0".into() } else { s }
}

fn trim_zeros(s: &str) -> &str {
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { s }
}

/// Commas between thousands.
fn grouped(s: &str) -> String {
    let (sign, rest) = s.strip_prefix('-').map_or(("", s), |r| ("-", r));
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    let (whole, tail) = rest.split_at(end);
    let mut out = String::from(sign);
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out.push_str(tail);
    out
}

// ---------------------------------------------------------------------------
// Sums
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Name(String),
    Op(char),
}

/// Functions of more than one number.
const MANY: &[&str] = &["min", "max", "avg", "average", "sum", "round", "log", "pow"];

fn tokens(t: &str) -> Option<Vec<Tok>> {
    let c: Vec<char> = t.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    // For each open bracket, whether commas in it part a function's numbers.
    let mut lists = Vec::new();
    while i < c.len() {
        let ch = c[i];
        match ch {
            // (These two mostly get one number: "log(1,000)".)
            '(' | '[' => lists.push(matches!(out.last(), Some(Tok::Name(n)) if MANY.contains(&n.as_str()) && !matches!(n.as_str(), "log" | "round"))),
            ')' | ']' => drop(lists.pop()),
            _ => {}
        }
        if ch.is_whitespace() {
            i += 1;
        } else if ch.is_ascii_digit() || (ch == '.' && c.get(i + 1).is_some_and(char::is_ascii_digit)) {
            let (n, next) = read_number(&c, i, !lists.last().copied().unwrap_or(false))?;
            out.push(Tok::Num(n));
            i = next;
        } else if ch.is_alphabetic() || ch == 'π' {
            let start = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
                // "3x4" is a product.
                if i - start == 1 && ch == 'x' && c.get(i).is_some_and(char::is_ascii_digit) {
                    break;
                }
            }
            out.push(Tok::Name(c[start..i].iter().collect()));
        } else {
            out.push(Tok::Op(match ch {
                '×' | '·' | '∙' => '*',
                '÷' | '∕' => '/',
                '−' | '–' => '-',
                '[' => '(',
                ']' => ')',
                '√' => '√',
                '*' if c.get(i + 1) == Some(&'*') => {
                    i += 1;
                    '^'
                }
                '+' | '-' | '*' | '/' | '^' | '%' | '!' | '(' | ')' | ',' => ch,
                _ => return None,
            }));
            i += 1;
        }
    }
    Some(out)
}

fn read_number(c: &[char], start: usize, commas: bool) -> Option<(f64, usize)> {
    for (mark, radix) in [('x', 16), ('b', 2), ('o', 8)] {
        if c[start] == '0' && c.get(start + 1) == Some(&mark) && c.get(start + 2).is_some_and(|d| d.is_digit(radix)) {
            let digits: String = c[start + 2..].iter().take_while(|d| d.is_ascii_alphanumeric()).collect();
            return Some((u64::from_str_radix(&digits, radix).ok()? as f64, start + 2 + digits.len()));
        }
    }
    let mut s = String::new();
    let mut i = start;
    let mut dot = false;
    while let Some(&ch) = c.get(i) {
        match ch {
            '0'..='9' => s.push(ch),
            '.' if !dot => {
                dot = true;
                s.push('.');
            }
            '_' if c.get(i + 1).is_some_and(char::is_ascii_digit) => {}
            // A thousands comma: exactly three digits follow it.
            // ("1000,100" is two numbers.)
            ',' if commas && !dot && (s.len() <= 3 || c[start..i].contains(&',')) && thousands(&c[i + 1..]) => {}
            'e' if exponent(&c[i + 1..]) => {
                s.push('e');
                i += 1;
                while let Some(&d) = c.get(i).filter(|d| d.is_ascii_digit() || matches!(d, '+' | '-') && s.ends_with('e')) {
                    s.push(d);
                    i += 1;
                }
                break;
            }
            _ => break,
        }
        i += 1;
    }
    let mut n: f64 = s.parse().ok()?;
    // "1.5k"
    if c.get(i) == Some(&'k') && !c.get(i + 1).is_some_and(|c| c.is_alphanumeric()) {
        n *= 1000.0;
        i += 1;
    }
    Some((n, i))
}

fn thousands(rest: &[char]) -> bool {
    rest.len() >= 3 && rest[..3].iter().all(char::is_ascii_digit) && !rest.get(3).is_some_and(char::is_ascii_digit)
}

fn exponent(rest: &[char]) -> bool {
    let digits = if matches!(rest.first(), Some('+' | '-')) { &rest[1..] } else { rest };
    digits.first().is_some_and(char::is_ascii_digit)
}

/// The value of a whole sum, and whether anything was worked out in it (a
/// lone number has nothing to answer).
fn sum(t: &str, ans: Option<f64>) -> Option<(f64, bool)> {
    let mut toks = tokens(t)?;
    words_to_signs(&mut toks);
    // Still being typed: "12 + 5 *".
    while matches!(toks.last(), Some(Tok::Op('+' | '-' | '*' | '/' | '^' | '(' | ','))) {
        toks.pop();
    }
    if toks.is_empty() || toks.len() > MAX_CHARS {
        return None;
    }
    let mut p = Parser { toks: &toks, at: 0, depth: 0, ans, worked: false };
    let v = p.add()?;
    (p.at == toks.len() && v.n.is_finite()).then_some((if v.percent { v.n / 100.0 } else { v.n }, p.worked))
}

fn words_to_signs(toks: &mut Vec<Tok>) {
    let mut out: Vec<Tok> = Vec::with_capacity(toks.len());
    let mut it = std::mem::take(toks).into_iter().peekable();
    while let Some(t) = it.next() {
        let Tok::Name(name) = &t else {
            out.push(t);
            continue;
        };
        let mut then = |word: &str| it.next_if(|t| matches!(t, Tok::Name(n) if n == word)).is_some();
        match name.as_str() {
            "plus" => out.push(Tok::Op('+')),
            "minus" => out.push(Tok::Op('-')),
            "times" | "x" => out.push(Tok::Op('*')),
            "multiplied" if then("by") => out.push(Tok::Op('*')),
            "divided" if then("by") => out.push(Tok::Op('/')),
            "over" => out.push(Tok::Op('/')),
            "percent" => out.push(Tok::Op('%')),
            "squared" => out.extend([Tok::Op('^'), Tok::Num(2.0)]),
            "cubed" => out.extend([Tok::Op('^'), Tok::Num(3.0)]),
            "square" if then("root") => {
                then("of");
                out.push(Tok::Op('√'));
            }
            "sqrt" => {
                then("of");
                out.push(Tok::Op('√'));
            }
            "to" if then("the") => {
                then("power");
                then("of");
                out.push(Tok::Op('^'));
            }
            _ => out.push(t),
        }
    }
    *toks = out;
}

#[derive(Clone, Copy)]
struct Val {
    n: f64,
    /// `n` percent, until it is used with something else.
    percent: bool,
}

impl Val {
    fn plain(self) -> f64 {
        if self.percent { self.n / 100.0 } else { self.n }
    }
}

struct Parser<'a> {
    toks: &'a [Tok],
    at: usize,
    depth: u32,
    ans: Option<f64>,
    worked: bool,
}

impl Parser<'_> {
    fn op(&self) -> Option<char> {
        match self.toks.get(self.at) {
            Some(Tok::Op(c)) => Some(*c),
            _ => None,
        }
    }

    fn take(&mut self, c: char) -> bool {
        let found = self.op() == Some(c);
        self.at += usize::from(found);
        found
    }

    fn word(&mut self, w: &str) -> bool {
        let found = matches!(self.toks.get(self.at), Some(Tok::Name(n)) if n == w);
        self.at += usize::from(found);
        found
    }

    fn add(&mut self) -> Option<Val> {
        let mut left = self.mul()?;
        while let Some(sign @ ('+' | '-')) = self.op() {
            self.at += 1;
            self.worked = true;
            let right = self.mul()?;
            // "50% + 2" is 2.5.
            if left.percent && !right.percent {
                left = Val { n: left.plain(), percent: false };
            }
            // "80 + 15%" adds 15% of the 80.
            let part = if right.percent && !left.percent { left.n * right.n / 100.0 } else { right.n };
            left.n = if sign == '+' { left.n + part } else { left.n - part };
        }
        Some(left)
    }

    fn mul(&mut self) -> Option<Val> {
        let mut left = self.sign()?;
        loop {
            let plain = |n| Val { n, percent: false };
            if self.take('*') {
                left = plain(left.plain() * self.sign()?.plain());
            } else if self.take('/') {
                let by = self.sign()?.plain();
                left = plain(left.plain() / by);
            } else if self.word("mod") {
                left = plain(left.plain().rem_euclid(self.sign()?.plain()));
            } else if self.word("of") {
                left = plain(left.plain() * self.sign()?.plain());
            } else if left.percent && self.word("off") {
                left = plain(self.sign()?.plain() * (1.0 - left.n / 100.0));
            } else if left.percent && self.word("on") {
                left = plain(self.sign()?.plain() * (1.0 + left.n / 100.0));
            } else if self.starts_factor() {
                left = plain(left.plain() * self.power()?.plain());
            } else {
                return Some(left);
            }
            self.worked = true;
        }
    }

    /// "2(3 + 4)", "2pi": a product without its sign.
    fn starts_factor(&self) -> bool {
        match self.toks.get(self.at) {
            Some(Tok::Op('(' | '√')) => true,
            Some(Tok::Name(n)) => constant(n).is_some() || function(n, 1.0).is_some(),
            _ => false,
        }
    }

    fn sign(&mut self) -> Option<Val> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let v = if self.take('-') {
            self.sign().map(|v| Val { n: -v.n, ..v })
        } else if self.take('+') {
            self.sign()
        } else {
            self.power()
        };
        self.depth -= 1;
        v
    }

    fn power(&mut self) -> Option<Val> {
        let base = self.postfix()?;
        if !self.take('^') {
            return Some(base);
        }
        self.worked = true;
        let by = self.sign()?.plain();
        Some(Val { n: base.plain().powf(by), percent: false })
    }

    fn postfix(&mut self) -> Option<Val> {
        let mut v = self.value()?;
        loop {
            if self.take('!') {
                self.worked = true;
                let n = v.plain();
                if !(0.0..=170.0).contains(&n) || n.fract() != 0.0 {
                    return None;
                }
                v = Val { n: (1..=n as u32).map(f64::from).product(), percent: false };
            } else if self.op() == Some('%') {
                self.at += 1;
                // "10 % 3" is what is left of a division; "10%" a share.
                let more = matches!(self.toks.get(self.at), Some(Tok::Num(_) | Tok::Op('(')));
                if more {
                    self.worked = true;
                    return Some(Val { n: v.plain().rem_euclid(self.sign()?.plain()), percent: false });
                }
                v = Val { n: v.plain(), percent: true };
            } else {
                return Some(v);
            }
        }
    }

    fn value(&mut self) -> Option<Val> {
        let plain = |n| Some(Val { n, percent: false });
        let tok = self.toks.get(self.at)?;
        self.at += 1;
        match tok {
            Tok::Num(n) => plain(*n),
            Tok::Op('(') => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return None;
                }
                let v = self.add()?;
                self.depth -= 1;
                // A bracket still open at the end is closed there.
                (self.take(')') || self.at == self.toks.len()).then_some(v)
            }
            Tok::Op('√') => {
                self.worked = true;
                let v = self.sign_power()?;
                plain(v.sqrt())
            }
            Tok::Op(_) => None,
            Tok::Name(n) if n == "ans" => plain(self.ans?),
            Tok::Name(n) => {
                if let Some(c) = constant(n) {
                    return plain(c);
                }
                function(n, 1.0)?;
                self.worked = true;
                if MANY.contains(&n.as_str()) && self.op() == Some('(') {
                    self.at += 1;
                    let args = self.args()?;
                    return plain(of_many(n, &args)?);
                }
                let arg = self.sign_power()?;
                plain(function(n, arg)?)
            }
        }
    }

    fn sign_power(&mut self) -> Option<f64> {
        self.sign().map(Val::plain)
    }

    fn args(&mut self) -> Option<Vec<f64>> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let mut out = vec![self.add()?.plain()];
        while self.take(',') {
            out.push(self.add()?.plain());
        }
        self.depth -= 1;
        (self.take(')') || self.at == self.toks.len()).then_some(out)
    }
}

fn constant(name: &str) -> Option<f64> {
    Some(match name {
        "pi" | "π" => std::f64::consts::PI,
        "tau" => std::f64::consts::TAU,
        "e" => std::f64::consts::E,
        "phi" => 1.618_033_988_749_895,
        _ => return None,
    })
}

/// Angles are in radians, as in most calculators' plain notation; `sind` and
/// the like take degrees.
fn function(name: &str, x: f64) -> Option<f64> {
    Some(match name {
        "sqrt" => x.sqrt(),
        "cbrt" => x.cbrt(),
        "abs" => x.abs(),
        "round" | "min" | "max" | "avg" | "average" | "sum" | "pow" => if name == "round" { x.round() } else { x },
        "floor" => x.floor(),
        "ceil" => x.ceil(),
        "ln" => x.ln(),
        "log" | "log10" => x.log10(),
        "log2" => x.log2(),
        "exp" => x.exp(),
        "sin" => x.sin(),
        "cos" => x.cos(),
        "tan" => x.tan(),
        "asin" => x.asin(),
        "acos" => x.acos(),
        "atan" => x.atan(),
        "sind" => x.to_radians().sin(),
        "cosd" => x.to_radians().cos(),
        "tand" => x.to_radians().tan(),
        _ => return None,
    })
}

fn of_many(name: &str, args: &[f64]) -> Option<f64> {
    let total: f64 = args.iter().sum();
    Some(match (name, args) {
        ("min", _) => args.iter().copied().fold(f64::INFINITY, f64::min),
        ("max", _) => args.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        ("sum", _) => total,
        ("avg" | "average", _) => total / args.len() as f64,
        ("pow", [a, b]) => a.powf(*b),
        ("log", [a, b]) => a.log(*b),
        ("round", [a, places]) if (0.0..=12.0).contains(places) => {
            let by = 10f64.powi(*places as i32);
            (a * by).round() / by
        }
        (_, [a]) => function(name, *a)?,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Units
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Of {
    Length,
    Mass,
    Volume,
    Area,
    Speed,
    Time,
    Data,
    Energy,
    Pressure,
    Angle,
    Temperature,
}

struct Unit {
    of: Of,
    /// In the unit its kind is counted in.
    size: f64,
    /// The first is the one shown.
    names: &'static [&'static str],
}

const fn u(of: Of, size: f64, names: &'static [&'static str]) -> Unit {
    Unit { of, size, names }
}

const UNITS: &[Unit] = &[
    u(Of::Length, 1.0, &["m", "meter", "meters", "metre", "metres"]),
    u(Of::Length, 1e3, &["km", "kilometer", "kilometers", "kilometre", "kilometres", "kms"]),
    u(Of::Length, 1e-2, &["cm", "centimeter", "centimeters", "centimetre", "centimetres"]),
    u(Of::Length, 1e-3, &["mm", "millimeter", "millimeters", "millimetre", "millimetres"]),
    u(Of::Length, 1e-6, &["µm", "um", "micrometer", "micrometers", "micron", "microns"]),
    u(Of::Length, 1e-9, &["nm", "nanometer", "nanometers", "nanometre", "nanometres"]),
    u(Of::Length, 0.0254, &["in", "inch", "inches", "\""]),
    u(Of::Length, 0.3048, &["ft", "foot", "feet", "'"]),
    u(Of::Length, 0.9144, &["yd", "yard", "yards"]),
    u(Of::Length, 1609.344, &["mi", "mile", "miles"]),
    u(Of::Length, 1852.0, &["nmi", "nautical mile", "nautical miles"]),
    u(Of::Length, 9.460_730_472_580_8e15, &["ly", "light year", "light years"]),
    u(Of::Mass, 1.0, &["g", "gram", "grams"]),
    u(Of::Mass, 1e3, &["kg", "kilogram", "kilograms", "kilo", "kilos", "kgs"]),
    u(Of::Mass, 1e-3, &["mg", "milligram", "milligrams"]),
    u(Of::Mass, 1e-6, &["µg", "ug", "mcg", "microgram", "micrograms"]),
    u(Of::Mass, 1e6, &["t", "tonne", "tonnes", "metric ton", "metric tons"]),
    u(Of::Mass, 453.592_37, &["lb", "lbs", "pound", "pounds"]),
    u(Of::Mass, 28.349_523_125, &["oz", "ounce", "ounces"]),
    u(Of::Mass, 6_350.293_18, &["st", "stone", "stones"]),
    u(Of::Mass, 907_184.74, &["ton", "tons", "short ton", "short tons"]),
    u(Of::Volume, 1.0, &["L", "l", "liter", "liters", "litre", "litres"]),
    u(Of::Volume, 1e-3, &["mL", "ml", "milliliter", "milliliters", "millilitre", "millilitres", "cc"]),
    u(Of::Volume, 1e3, &["m³", "m3", "cubic meter", "cubic meters", "cubic metre", "cubic metres"]),
    u(Of::Volume, 3.785_411_784, &["gal", "gallon", "gallons"]),
    u(Of::Volume, 0.946_352_946, &["qt", "quart", "quarts"]),
    u(Of::Volume, 0.473_176_473, &["pt", "pint", "pints"]),
    u(Of::Volume, 0.236_588_236_5, &["cups", "cup"]),
    u(Of::Volume, 0.029_573_529_562_5, &["fl oz", "floz", "fluid ounce", "fluid ounces"]),
    u(Of::Volume, 0.014_786_764_781_25, &["tbsp", "tablespoon", "tablespoons"]),
    u(Of::Volume, 0.004_928_921_593_75, &["tsp", "teaspoon", "teaspoons"]),
    u(Of::Area, 1.0, &["m²", "m2", "sqm", "square meter", "square meters", "square metre", "square metres"]),
    u(Of::Area, 1e6, &["km²", "km2", "square kilometer", "square kilometers", "square kilometre", "square kilometres"]),
    u(Of::Area, 0.092_903_04, &["ft²", "ft2", "sqft", "sq ft", "square foot", "square feet"]),
    u(Of::Area, 2_589_988.110_336, &["mi²", "mi2", "sq mi", "square mile", "square miles"]),
    u(Of::Area, 4_046.856_422_4, &["acres", "acre"]),
    u(Of::Area, 1e4, &["ha", "hectare", "hectares"]),
    u(Of::Speed, 1.0, &["m/s", "mps", "meters per second", "metres per second"]),
    u(Of::Speed, 1.0 / 3.6, &["km/h", "kph", "kmh", "kilometers per hour", "kilometres per hour"]),
    u(Of::Speed, 0.447_04, &["mph", "miles per hour"]),
    u(Of::Speed, 1852.0 / 3600.0, &["knots", "knot", "kn", "kt"]),
    u(Of::Time, 1.0, &["s", "sec", "secs", "second", "seconds"]),
    u(Of::Time, 1e-3, &["ms", "millisecond", "milliseconds"]),
    u(Of::Time, 60.0, &["min", "mins", "minute", "minutes"]),
    u(Of::Time, 3600.0, &["h", "hr", "hrs", "hour", "hours"]),
    u(Of::Time, 86_400.0, &["days", "day", "d"]),
    u(Of::Time, 604_800.0, &["weeks", "week", "wk", "wks"]),
    u(Of::Time, 2_629_746.0, &["months", "month"]),
    u(Of::Time, 31_556_952.0, &["years", "year", "yr", "yrs"]),
    u(Of::Data, 0.125, &["bits", "bit"]),
    u(Of::Data, 1.0, &["B", "b", "byte", "bytes"]),
    u(Of::Data, 1e3, &["KB", "kb", "kilobyte", "kilobytes"]),
    u(Of::Data, 1e6, &["MB", "mb", "megabyte", "megabytes"]),
    u(Of::Data, 1e9, &["GB", "gb", "gigabyte", "gigabytes"]),
    u(Of::Data, 1e12, &["TB", "tb", "terabyte", "terabytes"]),
    u(Of::Data, 1024.0, &["KiB", "kib", "kibibyte", "kibibytes"]),
    u(Of::Data, 1_048_576.0, &["MiB", "mib", "mebibyte", "mebibytes"]),
    u(Of::Data, 1_073_741_824.0, &["GiB", "gib", "gibibyte", "gibibytes"]),
    u(Of::Data, 1_099_511_627_776.0, &["TiB", "tib", "tebibyte", "tebibytes"]),
    u(Of::Energy, 1.0, &["J", "j", "joule", "joules"]),
    u(Of::Energy, 1e3, &["kJ", "kj", "kilojoule", "kilojoules"]),
    u(Of::Energy, 4_184.0, &["kcal", "calorie", "calories", "cal", "kilocalories"]),
    u(Of::Energy, 3.6e6, &["kWh", "kwh", "kilowatt hour", "kilowatt hours"]),
    u(Of::Energy, 1.602_176_634e-19, &["eV", "ev", "electronvolt", "electronvolts"]),
    u(Of::Pressure, 1.0, &["Pa", "pa", "pascal", "pascals"]),
    u(Of::Pressure, 1e3, &["kPa", "kpa", "kilopascal", "kilopascals"]),
    u(Of::Pressure, 1e5, &["bar", "bars"]),
    u(Of::Pressure, 101_325.0, &["atm", "atmosphere", "atmospheres"]),
    u(Of::Pressure, 6_894.757_293_168, &["psi"]),
    u(Of::Pressure, 133.322_387_415, &["mmHg", "mmhg", "torr"]),
    u(Of::Angle, 1.0, &["rad", "radian", "radians"]),
    u(Of::Angle, std::f64::consts::PI / 180.0, &["°", "deg", "degree", "degrees"]),
    u(Of::Temperature, 1.0, &["°C", "°c", "c", "celsius", "centigrade", "degrees c", "degrees celsius"]),
    u(Of::Temperature, 5.0 / 9.0, &["°F", "°f", "f", "fahrenheit", "degrees f", "degrees fahrenheit"]),
    u(Of::Temperature, 1.0, &["K", "k", "kelvin"]),
];

fn unit(name: &str) -> Option<&'static Unit> {
    let name = name.trim();
    UNITS.iter().find(|u| u.names.contains(&name))
}

/// Kelvins at zero of a temperature unit.
fn zero(u: &Unit) -> f64 {
    match u.names[0] {
        "°C" => 273.15,
        "°F" => 459.67 * 5.0 / 9.0,
        _ => 0.0,
    }
}

/// "5 km in miles", "5 ft 3 in to cm", "255 to hex".
fn convert(t: &str, around: &Around) -> Option<Answer> {
    // The last one, as "in" can be inches: "10 in in cm".
    let (at, sep) = [" to ", " in ", " as ", "->", " into ", "="].iter().filter_map(|s| t.rfind(s).map(|i| (i, s.len()))).max()?;
    let (from, to) = (t[..at].trim(), t[at + sep..].trim());
    if let Some(shown) = in_base(from, to, around) {
        return Some(Answer { copy: shown.clone(), shown, value: None });
    }
    if matches!(to, "%" | "percent" | "percentage") {
        let (n, _) = sum(from, around.ans)?;
        let copy = format!("{}%", format_number(n * 100.0));
        return Some(Answer { shown: copy.clone(), copy, value: Some(n) });
    }
    let into = unit(to)?;
    let (amount, of) = quantity(from, around.ans)?;
    if of.of != into.of {
        return None;
    }
    let value = if of.of == Of::Temperature {
        (amount * of.size + zero(of) - zero(into)) / into.size
    } else {
        amount * of.size / into.size
    };
    value.is_finite().then(|| number(value, into.names[0]))
}

fn in_base(from: &str, to: &str, around: &Around) -> Option<String> {
    let radix = match to {
        "hex" | "hexadecimal" => 16,
        "binary" | "bin" => 2,
        "octal" | "oct" => 8,
        "decimal" | "dec" => 10,
        _ => return None,
    };
    let (n, _) = sum(from, around.ans)?;
    if n.fract() != 0.0 || !(0.0..=9_007_199_254_740_992.0).contains(&n) {
        return None;
    }
    let n = n as u64;
    Some(match radix {
        16 => format!("0x{n:X}"),
        2 => format!("0b{n:b}"),
        8 => format!("0o{n:o}"),
        _ => n.to_string(),
    })
}

/// "5 km", "5km", "(2 + 3) kg", and one kind in several ("5 ft 3 in"),
/// counted in the last one named.
fn quantity(t: &str, ans: Option<f64>) -> Option<(f64, &'static Unit)> {
    // The unit is the longest name the text ends with that leaves a sum.
    let (split, last) = UNITS
        .iter()
        .flat_map(|u| u.names.iter().map(move |n| (n, u)))
        .filter(|(n, _)| t.ends_with(**n))
        .map(|(n, u)| (t.len() - n.len(), u))
        // Not the end of another word.
        .filter(|(i, _)| *i > 0 && t.is_char_boundary(*i) && !(t[..*i].ends_with(char::is_alphabetic) && t[*i..].starts_with(char::is_alphabetic)))
        .min_by_key(|(i, _)| *i)?;
    let amount = t[..split].trim_end();
    if let Some((n, _)) = sum(amount, ans) {
        return Some((n, last));
    }
    // "5 ft 3" before its last unit.
    let digits = amount.rfind(|c: char| !(c.is_ascii_digit() || c == '.')).map_or(0, |i| i + amount[i..].chars().next().map_or(1, char::len_utf8));
    let n: f64 = amount[digits..].parse().ok()?;
    let (more, bigger) = quantity(amount[..digits].trim_end(), ans)?;
    (bigger.of == last.of && last.of != Of::Temperature).then_some((more * bigger.size / last.size + n, last))
}

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

/// "days until dec 25", "2 weeks from friday", "today + 45 days", "days
/// between jan 5 and mar 1".
fn dates(t: &str, around: &Around) -> Option<Answer> {
    let today = around.now.date();
    let day = |s: &str| day_words(s, around);
    let t = t.strip_prefix("how many ").unwrap_or(t);
    for (name, size) in [("days", 1), ("weeks", 7), ("day", 1), ("week", 7)] {
        let Some(rest) = t.strip_prefix(name).and_then(|r| r.strip_prefix(' ')) else { continue };
        let days = if let Some(d) = rest.strip_prefix("until ").or_else(|| rest.strip_prefix("till ")).or_else(|| rest.strip_prefix("to ")) {
            day(d)? - today
        } else if let Some(d) = rest.strip_prefix("since ") {
            today - past(day_words(d, around)?, d, today)
        } else {
            let (a, b) = rest.strip_prefix("between ")?.split_once(" and ")?;
            // Without a year both are the next there is: from the first to the
            // second, not from the next first one back to it.
            let b = day(b)?;
            (b - past(day(a)?, a, b)).abs()
        };
        let n = days.num_days() as f64 / f64::from(size);
        let one = n.abs() == 1.0;
        let what = if size == 1 { "day" } else { "week" };
        return Some(number((n * 10.0).round() / 10.0, &format!("{what}{}", if one { "" } else { "s" })));
    }
    if let Some(d) = t.strip_prefix("what day is ").or_else(|| t.strip_prefix("day of ")) {
        return Some(date(day(d)?));
    }
    // "3 weeks from friday", "10 days ago", "2 days before mar 3".
    let (count, rest) = span(t)?;
    if rest.is_empty() {
        return None;
    }
    let (from, back) = if rest == "ago" {
        (today, true)
    } else if let Some(d) = rest.strip_prefix("from ").or_else(|| rest.strip_prefix("after ")) {
        (day(d)?, false)
    } else {
        (day(rest.strip_prefix("before ")?)?, true)
    };
    Some(date(shifted(from, count, back)?))
}

/// "today + 45 days", "friday - 2 weeks".
fn day_sum(t: &str, around: &Around) -> Option<Answer> {
    let at = t.rfind(['+', '-', '−'])?;
    let sign = t[at..].chars().next()?;
    let (count, rest) = span(t[at + sign.len_utf8()..].trim())?;
    if !rest.is_empty() || !t[..at].contains(|c: char| c.is_alphabetic()) {
        return None;
    }
    Some(date(shifted(day_words(t[..at].trim(), around)?, count, sign != '+')?))
}

fn date(d: NaiveDate) -> Answer {
    let s = d.format("%A, %b %-d, %Y").to_string();
    Answer { shown: s.clone(), copy: s, value: None }
}

#[derive(Clone, Copy)]
enum Span {
    Days(u64),
    Months(u32),
}

fn span(t: &str) -> Option<(Span, &str)> {
    let (n, rest) = t.split_once(' ')?;
    let n: u32 = if matches!(n, "a" | "an" | "one") { 1 } else { n.parse().ok().filter(|n| *n <= 100_000)? };
    let (what, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    let count = match what {
        "day" | "days" => Span::Days(n.into()),
        "week" | "weeks" => Span::Days(u64::from(n) * 7),
        "month" | "months" => Span::Months(n),
        "year" | "years" => Span::Months(n.checked_mul(12)?),
        _ => return None,
    };
    Some((count, rest.trim()))
}

fn shifted(d: NaiveDate, by: Span, back: bool) -> Option<NaiveDate> {
    match (by, back) {
        (Span::Days(n), false) => d.checked_add_days(Days::new(n)),
        (Span::Days(n), true) => d.checked_sub_days(Days::new(n)),
        (Span::Months(n), false) => d.checked_add_months(Months::new(n)),
        (Span::Months(n), true) => d.checked_sub_months(Months::new(n)),
    }
    .filter(|d| (1..=9999).contains(&d.year()))
}

fn day_words(s: &str, around: &Around) -> Option<NaiveDate> {
    let s = s.trim();
    let today = around.now.date();
    match s {
        "now" | "today" => return Some(today),
        "yesterday" => return today.pred_opt(),
        "christmas" => return NaiveDate::from_ymd_opt(today.year(), 12, 25).map(|d| ahead(d, today)),
        "new year" | "new years" | "new year's" => return NaiveDate::from_ymd_opt(today.year() + 1, 1, 1),
        _ => {}
    }
    crate::quickadd::day_only(s, around.now, around.monday).filter(|(_, time)| time.is_none()).map(|(d, _)| d)
}

fn ahead(d: NaiveDate, today: NaiveDate) -> NaiveDate {
    if d < today { d.checked_add_months(Months::new(12)).unwrap_or(d) } else { d }
}

/// "since jan 5": the add-task parser reads dates as still to come, so one
/// without a year is the last that was.
fn past(d: NaiveDate, words: &str, today: NaiveDate) -> NaiveDate {
    if d <= today { return d; }
    // (In "fri dec 25" the day says it.)
    let day = words.contains(|c: char| c.is_ascii_digit());
    if !day && words.split_whitespace().any(|w| crate::quickadd::weekday_from(&w.to_lowercase()).is_some()) {
        let weeks = ((d - today).num_days() as u64).div_ceil(7);
        return d.checked_sub_days(Days::new(weeks * 7)).unwrap_or(d);
    }
    // "2027", "2027-03-01" or "3/1/27".
    let year = words.split(|c: char| !c.is_ascii_digit()).any(|n| n.len() == 4) || words.matches('/').count() == 2;
    if year { return d; }
    d.checked_sub_months(Months::new(12)).filter(|d| *d <= today).unwrap_or(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn around() -> Around {
        // A Tuesday.
        let now = NaiveDate::from_ymd_opt(2026, 3, 10).unwrap().and_hms_opt(9, 0, 0).unwrap();
        Around { now, monday: true, ans: Some(12.0) }
    }

    fn shown(t: &str) -> Option<String> {
        answer(t, false, &around()).map(|a| a.shown)
    }

    #[test]
    fn sums() {
        for (t, want) in [
            ("2+2", "4"),
            ("2 + 3 * 4", "14"),
            ("(2+3)*4", "20"),
            ("-2^2", "-4"),
            ("2^3^2", "512"),
            ("2**10", "1,024"),
            ("10/4", "2.5"),
            ("0.1+0.2", "0.3"),
            ("1/3", "0.333333333333"),
            ("1,250.50 * 2", "2,501"),
            ("10 % 3", "1"),
            ("10 mod 3", "1"),
            ("5!", "120"),
            ("2(3+4)", "14"),
            ("2pi", "6.28318530718"),
            ("sqrt(16) + 1", "5"),
            ("sqrt 16", "4"),
            ("square root of 81", "9"),
            ("3x4", "12"),
            ("3 x 4", "12"),
            ("6 × 7 ÷ 2", "21"),
            ("5 squared", "25"),
            ("12 divided by 4", "3"),
            ("what is 7 times 8?", "56"),
            ("max(3, 9, 4)", "9"),
            ("round(3.14159, 2)", "3.14"),
            ("avg(1, 2, 3, 6)", "3"),
            ("0xff + 1", "256"),
            ("1.5k + 300", "1,800"),
            ("1e3 * 2", "2,000"),
            ("ans * 2", "24"),
            ("2^0.5", "1.41421356237"),
            ("1000000 * 1000000", "1,000,000,000,000"),
            ("2^80", "1.20892582e24"),
        ] {
            assert_eq!(shown(t).as_deref(), Some(want), "{t}");
        }
    }

    #[test]
    fn percentages() {
        for (t, want) in [
            ("15% of 80", "12"),
            ("80 + 15%", "92"),
            ("80 - 15%", "68"),
            ("80 * 15%", "12"),
            ("20% off 50", "40"),
            ("20% on 50", "60"),
            ("20/80 as %", "25%"),
            ("5% + 5%", "0.1"),
        ] {
            assert_eq!(shown(t).as_deref(), Some(want), "{t}");
        }
    }

    #[test]
    fn a_sum_still_being_typed_has_the_answer_so_far() {
        assert_eq!(shown("12 + 5 *").as_deref(), Some("17"));
        assert_eq!(shown("(12 + 5").as_deref(), Some("17"));
        assert_eq!(shown("12 +"), None);
    }

    #[test]
    fn commas_part_the_numbers_of_a_function() {
        for (t, want) in [("min(1,234)", "1"), ("min(1, 234)", "1"), ("pow(2,100)/2^99", "2"), ("sqrt(1,000,000)", "1,000"), ("max((1,234), 5)", "1,234"), ("1,234 + 1", "1,235"), ("50% + 2", "2.5"), ("log(1,000)", "3"), ("log(8, 2)", "3"), ("log(1000,100)", "1.5"), ("log(1000000,1000)", "2"), ("log(1,000,000)", "6"), ("round(1,234.5)", "1,235"), ("round(2.345, 2)", "2.35"), ("50% - 2", "-1.5"), ("80 + 15%", "92"), ("10% + 5%", "0.15")] {
            assert_eq!(shown(t).as_deref(), Some(want), "{t}");
        }
    }

    #[test]
    fn searches_are_not_sums() {
        for t in ["42", "math", "notes", "cs 101", "week 3", "2026-03-15", "555-0100-22", "1/2/27", "pi", "e", "a+b", "to-do", "chapter 3-4", "", "+", "()", "log", "min", "5 km", "in 5 min", "x", "3 pages in notes"] {
            assert_eq!(shown(t), None, "{t}");
        }
        assert_eq!(answer("pi", true, &around()).unwrap().shown, "3.14159265359");
        assert_eq!(shown("5 / 0"), None);
        assert_eq!(shown("200!"), None);
    }

    #[test]
    fn very_deep_sums_have_no_answer_and_do_not_crash() {
        assert_eq!(shown(&format!("{}1+1", "(".repeat(190))), None);
        assert_eq!(shown(&format!("{}1", "-".repeat(190))), None);
        assert_eq!(shown(&"2^".repeat(99)), None);
        for t in ["((((", "))))", "1..2", "%%", "!!", "5 to", " to cm", "' to cm", "√", "min(,)", "0x", "1e", "é+1", "5°", "\u{301}"] {
            let _ = answer(t, true, &around());
        }
    }

    #[test]
    fn conversions() {
        for (t, want) in [
            ("5 km to miles", "3.10685596119 mi"),
            ("5km in mi", "3.10685596119 mi"),
            ("10 in in cm", "25.4 cm"),
            ("5 ft 3 in to cm", "160.02 cm"),
            ("5'3\" in cm", "160.02 cm"),
            ("convert 2 lbs to kg", "0.90718474 kg"),
            ("72 f to c", "22.2222222222 °C"),
            ("100 celsius in fahrenheit", "212 °F"),
            ("0 c in k", "273.15 K"),
            ("-40 f to c", "-40 °C"),
            ("90 min in hours", "1.5 h"),
            ("2 cups to ml", "473.176473 mL"),
            ("1 gb in mb", "1,000 MB"),
            ("60 mph to km/h", "96.56064 km/h"),
            ("(2+3) kg in g", "5,000 g"),
            ("255 in hex", "0xFF"),
            ("0xff to decimal", "255"),
            ("5 to binary", "0b101"),
        ] {
            assert_eq!(shown(t).as_deref(), Some(want), "{t}");
        }
        for t in ["5 km to kg", "notes to self", "essay to pt", "move to cm", "3 days in notes"] {
            assert_eq!(shown(t), None, "{t}");
        }
    }

    #[test]
    fn questions_about_dates() {
        for (t, want) in [
            ("days until mar 20", "10 days"),
            ("how many days until christmas", "290 days"),
            ("days until tomorrow", "1 day"),
            ("days since mar 1", "9 days"),
            ("days since dec 25", "75 days"),
            ("weeks until mar 24", "2 weeks"),
            ("days since friday", "4 days"),
            ("days since thurs", "5 days"),
            ("days since fri dec 25", "75 days"),
            ("days since fri mar 5 2027", "-360 days"),
            ("days since 2027-03-01", "-356 days"),
            ("days since 3/1/27", "-356 days"),
            ("days between mar 1 and mar 15", "14 days"),
            ("2 weeks from today", "Tuesday, Mar 24, 2026"),
            ("3 days ago", "Saturday, Mar 7, 2026"),
            ("10 days after mar 20", "Monday, Mar 30, 2026"),
            ("today + 45 days", "Friday, Apr 24, 2026"),
            ("today - 1 month", "Tuesday, Feb 10, 2026"),
        ] {
            assert_eq!(shown(t).as_deref(), Some(want), "{t}");
        }
        assert_eq!(shown("days"), None);
        assert_eq!(shown("days of our lives"), None);
        assert_eq!(shown("100000 years from today"), None);
    }
}
