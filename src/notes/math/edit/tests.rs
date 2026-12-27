use super::super::tests::SAMPLES;
use super::*;

/// An equation being typed, its caret where `|` is.
struct T {
    tex: String,
    caret: Caret,
}

impl T {
    fn new(tex: &str) -> Self {
        let mut t = T::plain(&tex.replacen('|', "", 1));
        t.caret.put(tex.find('|').unwrap_or(t.tex.len()), false);
        t
    }

    fn plain(tex: &str) -> Self {
        let mut t = T { tex: tex.to_owned(), caret: Caret::default() };
        assert!(t.caret.follow(&mut t.tex), "{tex}");
        t
    }

    /// Characters are typed; `<>` have other keys between them.
    fn keys(mut self, keys: &str) -> Self {
        let mut rest = keys;
        while let Some(c) = rest.chars().next() {
            let key = rest.strip_prefix('<').and_then(|r| r.split_once('>'));
            let Some((key, after)) = key else {
                assert_eq!(self.caret.text(&mut self.tex, c.encode_utf8(&mut [0; 4])), None);
                rest = &rest[c.len_utf8()..];
                continue;
            };
            rest = after;
            let (c, tex) = (&mut self.caret, &mut self.tex);
            match key {
                "l" => c.go(Go::Left, false),
                "r" => c.go(Go::Right, false),
                "u" => c.go(Go::Up, false),
                "d" => c.go(Go::Down, false),
                "L" => c.go(Go::Left, true),
                "R" => c.go(Go::Right, true),
                "home" => c.go(Go::Start, false),
                "end" => c.go(Go::End, false),
                "all" => c.select_all(),
                "tab" => c.tab(false),
                "back" => c.tab(true),
                "bs" => c.backspace(tex),
                "del" => c.delete(tex),
                "undo" => c.undo(tex),
                "redo" => c.redo(tex),
                "line" => c.new_line(tex),
                "+row" => c.change(tex, Change::AddRow),
                "-row" => c.change(tex, Change::RemoveRow),
                "+col" => c.change(tex, Change::AddColumn),
                "-col" => c.change(tex, Change::RemoveColumn),
                part => c.part(tex, part),
            }
        }
        self
    }

    fn shown(&self) -> String {
        let mut out = self.tex.clone();
        out.insert(self.caret.at(), '|');
        out
    }
}

#[track_caller]
fn check(from: &str, keys: &str, to: &str) {
    assert_eq!(T::new(from).keys(keys).shown(), to, "{from} then {keys}");
}

#[test]
fn typing_needs_no_latex() {
    check("", "E=mc^2", "E=mc^{2|}");
    check("", "x^2 +1", "x^{2}+1|");
    check("", "x^2<r>+1", "x^{2}+1|");
    check("", "x_1^2 ", "x_{1}^{2}|");
    check("", "1/2", r"\frac{1}{2|}");
    check("", "/1<tab>2<tab>+x", r"\frac{1}{2}+x|");
    check("", "(a+b)/c", r"\frac{a+b}{c|}");
    check("", "f(x)/2", r"\frac{f(x)}{2|}");
    check("", "a+bc/2", r"a+\frac{bc}{2|}");
    check("", "2*3", r"2\cdot3|");
    check("", "a<=b", r"a\le b|");
    check("", "a!=b>=c->d", r"a\ne b\ge c\to d|");
    check("", "5%", r"5\%|");
    check("", "sinx", r"\sin x|");
    check("", "2sinhx", r"2\sinh x|");
    check("", "arcsin", r"\arcsin|");
    check("", "2pir", r"2\pi r|");
    check("", "sqrtx<tab>+1", r"\sqrt{x}+1|");
    check("", "f'(x)", "f'(x)|");
    // Someone who knows LaTeX is not in the way.
    check("", "x^{10}y", "x^{10}y|");
    check("", "{a}", r"\{a\}|");
    check("", "^", "|{}^{}");
    check("", "a+^", "a+|{}^{}");
    check("", "a+^b<r>2", "a+b^{2|}");
}

#[test]
fn a_backslash_is_left_to_the_latex() {
    let mut t = T::new("");
    assert_eq!(t.caret.text(&mut t.tex, r"2\pi r"), Some(r"\pi r"));
    assert_eq!(t.shown(), "2|");
    let mut t = T::new(r"\text{|}");
    assert_eq!(t.caret.text(&mut t.tex, r"a\b"), None);
    assert_eq!(t.shown(), r"\text{a\\b|}");
}

#[test]
fn buttons_write_at_the_caret() {
    check("a|b", r"<\frac{}{}>", r"a\frac{|}{}b");
    check("a|b", r"<\pi>", r"a\pi |b");
    check("x|", "<^{}>3", "x^{3|}");
    check("", "<_{}>x<tab>i", "x_{i|}");
    check("", r"<\sum_{}^{}>i=1<tab>n<tab>i", r"\sum_{i=1}^{n}i|");
    check("", r"<\sqrt[]{}>3<tab>x", r"\sqrt[3]{x|}");
    check("", r"<\left({}\right)>x<tab>2", r"\left(x\right)2|");
    check("", r"<\text{}>if so<tab>x", r"\text{if so}x|");
    check(r"\text{a|}", r"<\pi>", r"\text{a}\pi|");
    check("a|", r"<^\circ>", r"a^{\circ}|");
    check("a^{2}|", r"<^\circ>", r"a^{2}\degree|");
    check("a+b", r"<all><\frac{}{}>", r"\frac{a+b}{|}");
    check("a+b", r"<all><\sqrt{}>", r"\sqrt{a+b}|");
    check("a+b", "<all>/2", r"\frac{a+b}{2|}");
    check("ab", "<L>^2", "ab^{2|}");
    check("", r"<\vec{}>v<tab>=", r"\vec{v}=|");
}

#[test]
fn arrows_go_through_every_part() {
    let mut t = T::new(r"|\frac{a}{b}^{2}");
    let mut seen = vec![t.shown()];
    for _ in 0..7 {
        t = t.keys("<r>");
        seen.push(t.shown());
    }
    assert_eq!(seen, [r"|\frac{a}{b}^{2}", r"\frac{|a}{b}^{2}", r"\frac{a|}{b}^{2}", r"\frac{a}{|b}^{2}", r"\frac{a}{b|}^{2}", r"\frac{a}{b}|^{2}", r"\frac{a}{b}^{|2}", r"\frac{a}{b}^{2|}"]);
    check(r"\frac{a|}{b}", "<d>", r"\frac{a}{b|}");
    check(r"\frac{a}{b|}", "<u>", r"\frac{a|}{b}");
    check(r"\frac{ab|}{c}", "<home>", r"\frac{|ab}{c}");
    check(r"\frac{a|}{c}+", "<tab><tab>", r"\frac{a}{c}|+");
    check(r"x+\frac{a}{c|}", "<back><back>", r"x+|\frac{a}{c}");
}

#[test]
fn backspace_goes_into_parts_and_takes_empty_ones() {
    check("ab|", "<bs>", "a|");
    check(r"a\pi|", "<bs>", "a|");
    check("x^{2}|", "<bs>", "x^{2|}");
    check("x^{2}|", "<bs><bs>", "x^{|}");
    check("x^{2}|", "<bs><bs><bs>", "x|");
    check("x_{1}^{2}|", "<bs><bs><bs>", "x_{1}|");
    check(r"\frac{a}{b}|", "<bs><bs>", r"\frac{a}{|}");
    check(r"\frac{a}{b}|", "<bs><bs><bs><bs>", r"\frac{|}{}");
    check(r"1+\frac{a}{b}|", "<bs><bs><bs><bs><bs>", "1+|");
    check(r"\sqrt{|x}", "<bs>", "|x");
    check(r"\sqrt[]{x}", "<home><r><bs>", r"\sqrt{|x}");
    check("x|^{2}", "<bs>", "|{}^{2}");
    check("x|^{2}", "<bs>y", "y|^{2}");
    check("", "^<bs>", "|");
    check("a", r"<^{}><bs>b", "ab|");
    check(r"\mathbb{R}|", "<bs>", "|");
    check("f'|", "<bs>", "f|");
    check(r"\left(x\right)|", "<bs><bs><bs>", "|");
    check("|ab", "<del>", "|b");
    check(r"|\sqrt{a}", "<del><del>", r"\sqrt{|}");
    check(r"\pi|2x", "<del>", r"\pi |x");
    check(r"\text{ab|}", "<bs><bs><bs>", "|");
}

#[test]
fn a_selection_is_whole_parts() {
    check(r"a+\frac{b|}{c}+d", "<R>x", r"a+x|+d");
    check("a+b|", "<L><L>c", "ac|");
    check(r"a\frac{b}{c}|", "<L><bs>", "a|");
    let t = T::new("a+b|").keys("<L><L>");
    assert_eq!(t.caret.copied(), Some("+b"));
    let t = T::new(r"x|+\frac{b}{c}").keys("<R><R>");
    assert_eq!(t.caret.copied(), Some(r"+\frac{b}{c}"));
}

#[test]
fn tables_grow_and_shrink() {
    let matrix = r"<\begin{pmatrix} {} & {} \\ {} & {} \end{pmatrix}>";
    check("", &format!("{matrix}1<tab>2<tab>3<tab>4"), r"\begin{pmatrix} 1 & 2 \\ 3 & 4| \end{pmatrix}");
    check("", &format!("{matrix}1<+col>2"), r"\begin{pmatrix} 1 & 2| & {} \\ {} & {} & {} \end{pmatrix}");
    check("", &format!("{matrix}1<+row>2"), r"\begin{pmatrix} 1 & {} \\ 2| & {} \\ {} & {} \end{pmatrix}");
    check(r"\begin{matrix} a|b & c \\ d & e \end{matrix}", "<-row>", r"\begin{matrix} |d & e \end{matrix}");
    check(r"\begin{matrix} a & c| \\ d & e \end{matrix}", "<-col>", r"\begin{matrix} a| \\ d \end{matrix}");
    check(r"\begin{matrix} a \\ d| \end{matrix}", "<bs><bs>", r"\begin{matrix} a| \end{matrix}");
    check(r"\begin{matrix} a| \end{matrix}", "<bs><bs>", "|");
    check("", "a=b<line>=c", r"\begin{aligned} a &=b \\ {} & =c| \end{aligned}");
    check("", "a<line>b<line>c", r"\begin{gathered} a \\ b \\ c| \end{gathered}");
    assert_eq!(T::new("ab").caret.table(), None);
}

#[test]
fn undo_and_redo() {
    check("", "ab<undo>", "a|");
    check("", "ab<undo><undo><redo><redo>", "ab|");
    // A name made of letters goes back to them first.
    check("", "pi<undo>", "pi|");
}

#[test]
fn pasted_latex_is_read_and_nothing_else() {
    let mut t = T::new("a|b");
    t.caret.paste(&mut t.tex, r"$\frac12$");
    assert_eq!(t.shown(), r"a\frac{1}{2}|b");
    t.caret.paste(&mut t.tex, r"\frac{");
    assert_eq!(t.shown(), r"a\frac{1}{2}|b");
}

#[test]
fn braces_and_places_leave_an_equation_as_it_is() {
    for source in SAMPLES {
        let whole = braced(source);
        assert_eq!(braced(&whole), whole, "{source}");
        for display in [true, false] {
            let draw = |s: &str| super::super::equation(s, display, &mut |_| 0.6).unwrap();
            let look = |eq: &Equation| {
                let parts: Vec<String> = eq.parts.iter().filter(|p| !matches!(p.shape, Shape::Stop { .. })).map(|p| format!("{:.3} {:.3} {:?}", p.x, p.y, p.shape)).collect();
                (format!("{:.3} {:.3} {:.3}", eq.width, eq.height, eq.depth), parts)
            };
            let plain = look(&draw(source));
            assert_eq!(look(&draw(&whole)), plain, "{source}");
            // An empty box is all that edited ones have more.
            let (edited, stops) = equation(&whole, display, &mut |_| 0.6).unwrap();
            if stops.iter().all(|s| !s.empty) {
                assert_eq!(look(&edited), plain, "{source}");
            }
            assert!(stops.len() > 1);
        }
    }
}

/// Any keys in any order: it can always be read, the caret is always at a
/// place, and every place can be typed at.
#[test]
fn random_keys_never_break_an_equation() {
    let keys = [
        "<l>", "<r>", "<u>", "<d>", "<L>", "<R>", "<home>", "<end>", "<tab>", "<back>", "<bs>", "<bs>", "<bs>", "<del>", "<undo>", "<redo>", "<line>",
        "<+row>", "<-row>", "<+col>", "<-col>", "<all>", "x", "2", "+", "=", "^", "_", "/", "(", ")", "[", "]", "{", "}", "|", "'", " ", "*", ",", "&", "%", "$", "é", "s", "i", "n", "pi",
        r"<\frac{}{}>", r"<\sqrt[]{}>", r"<\left({}\right)>", r"<\text{}>", r"<\sum_{}^{}>", r"<\begin{pmatrix} {} & {} \\ {} & {} \end{pmatrix}>", r"<\underbrace{}_{}>",
        r"<\mathbb{R}>", r"<^\circ>", r"<\xrightarrow{}>", r"<\begin{cases} {} & \text{if } \\ {} & \text{otherwise} \end{cases}>", r"<\alpha>",
    ];
    let mut seed = 5u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    for round in 0..120 {
        let mut t = T::plain(if round < 40 { "" } else { SAMPLES[round % SAMPLES.len()] });
        let mut done = String::new();
        for _ in 0..60 {
            let key = keys[next(keys.len())];
            done.push_str(key);
            t = t.keys(key);
            let map = Map::new(&t.tex).unwrap_or_else(|| panic!("{} after {done}", t.tex));
            assert!(map.stop(t.caret.at()).is_some(), "{} after {done}", t.shown());
            assert_eq!(braced(&t.tex), t.tex, "after {done}");
            if let Some(range) = t.caret.selected() {
                assert!(range.start < range.end && map.stop(range.start).is_some() && map.stop(range.end).is_some(), "{} after {done}", t.shown());
            }
            assert!(t.tex.is_empty() || super::super::problem(&t.tex).is_none(), "{}", t.tex);
        }
        // A letter goes in everywhere, and backspace takes it out again.
        for at in Map::new(&t.tex).unwrap().stops.iter().map(|s| s.at) {
            let mut one = T { tex: t.tex.clone(), caret: Caret::default() };
            assert!(one.caret.follow(&mut one.tex));
            one.caret.put(at, false);
            let was = one.tex.len();
            one = one.keys("7");
            assert!(one.tex.len() + 1 >= was && one.tex != t.tex, "at {at} of {} after {done}", t.tex);
        }
    }
}

#[test]
fn long_ones_stay_quick() {
    let mut t = T::new(&"x+".repeat(200));
    let start = std::time::Instant::now();
    for _ in 0..20 {
        t = t.keys("y<l><r>");
    }
    assert!(start.elapsed() < std::time::Duration::from_secs(4), "{:?}", start.elapsed());
}

/// What is empty now was a source too: going on from it leaves nothing to redo.
#[test]
fn latex_written_after_an_undo_stays() {
    let mut t = T::new("").keys("x<undo>");
    t.tex = "y".into();
    assert!(t.caret.follow(&mut t.tex));
    t = t.keys("<redo>");
    assert_eq!(t.tex, "y");
    assert_eq!(t.keys("<undo>").tex, "");
}

#[test]
fn words_are_pasted_as_they_are() {
    let paste = |from: &str, text: &str| {
        let mut t = T::new(from);
        t.caret.paste(&mut t.tex, text);
        t.shown()
    };
    assert_eq!(paste(r"\text{a|}", " cost $5\n"), r"\text{a cost \$5 |}");
    // Copied from words, it is written as there already.
    let mut t = T::new(r"\text{|a\$\&b}").keys("<R><R><R>");
    let copied = t.caret.copied().unwrap().to_owned();
    assert_eq!(copied, r"a\$\&");
    assert!(t.caret.cut(&mut t.tex));
    t.caret.paste(&mut t.tex, &copied);
    assert_eq!(t.shown(), r"\text{a\$\&|b}");
    assert_eq!(paste(r"\text{|}", r"C:\x"), r"\text{C:\\x|}");
    // Too long: nothing changes, and at once.
    let started = std::time::Instant::now();
    assert_eq!(paste(r"\text{|}", &"$".repeat(1 << 20)), r"\text{|}");
    assert!(started.elapsed().as_secs() < 2);
}

#[test]
fn a_cell_divided_by_over_is_one_cell() {
    for (over, at) in [(r"a|\over b", 1), (r"a\over b|", 2), (r"a\choose |b", 3), (r"|a\atop b", 4)] {
        check(&format!(r"\begin{{matrix}}{over}&c\\d&e\end{{matrix}}"), "<-row>", r"\begin{matrix}|d&e\end{matrix}");
        assert_eq!(T::new(&format!("{over}&c")).caret.table(), Some(false), "{at}");
    }
    check(r"\begin{matrix}a|\over b&c\\d&e\end{matrix}", "<+col>", r"\begin{matrix}a\over b & |{}&c\\d & {}&e\end{matrix}");
}

/// A last `\\` starts no row that shows, and none is written after it.
#[test]
fn an_empty_last_line_is_no_row() {
    let t = T::new(r"\begin{matrix}a|&b\\c&d\\\end{matrix}").keys("<+col>");
    assert_eq!(t.tex, r"\begin{matrix}a & {}&b\\c & {}&d\\\end{matrix}");
}

/// A click in an equation in a line of text finds the same places as one on
/// its own line.
#[test]
fn places_are_the_same_in_a_line_of_text() {
    for source in SAMPLES {
        let whole = braced(source);
        let at = |display| equation(&whole, display, &mut |_| 0.6).unwrap().1.iter().map(|s| s.at).collect::<Vec<_>>();
        assert_eq!(at(true), at(false), "{source}");
    }
}
