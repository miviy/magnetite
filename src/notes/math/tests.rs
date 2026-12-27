use super::*;

/// Equations with every kind of part, for the tests that take any.
pub(super) const SAMPLES: [&str; 33] = [
    r"E = mc^2",
    r"x = \frac{-b \pm \sqrt{b^2 - 4ac}}{2a}",
    r"\sum_{n=1}^{\infty} \frac{1}{n^2} = \frac{\pi^2}{6}",
    r"\int_{-\infty}^{\infty} e^{-x^2}\,dx = \sqrt{\pi}",
    r"\oint_{\partial\Omega} \mathbf{E}\cdot d\mathbf{S} = \frac{Q}{\varepsilon_0}",
    r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}\begin{bmatrix} x_1 \\ x_2 \\ x_3 \\ \vdots \\ x_n \end{bmatrix}",
    r"f(x) = \begin{cases} x^2 & \text{if } x > 0 \\ 0 & \text{otherwise} \end{cases}",
    r"\left( \frac{\frac{a}{b}}{\frac{c}{d}} \right)^{2} + \left[\sum_i x_i\right] + \left\{\, x \,\middle|\, \frac{1}{x} \right\}",
    r"\lim_{x \to 0} \frac{\sin x}{x} = 1 \implies \max_{1 \le i \le n} a_i",
    r"\hat{x} + \bar{y} + \vec{v} + \dot{q} + \ddot{q} + \tilde{n} + \widehat{abc} + \overline{AB} + \overrightarrow{PQ}",
    r"\sqrt[3]{x^3 + y^3} + \sqrt{\sqrt{\sqrt{x}}} + \sqrt{\frac{a}{b}}",
    r"\underbrace{a + b + \cdots + z}_{26} + \overbrace{1 + 2 + 3}^{\text{three}}",
    r"\mathbb{R}^n, \mathcal{L}\{f\}, \mathfrak{g}, \mathsf{T}, \mathtt{code}, \mathscr{F}, \mathrm{d}x",
    r"f'(x) + f''(x) + x_{i_j}^{2^k} + {}^{14}_{6}\mathrm{C}",
    r"\binom{n}{k} = \frac{n!}{k!(n-k)!}",
    r"\begin{aligned} (a+b)^2 &= a^2 + 2ab + b^2 \\ (a-b)^2 &= a^2 - 2ab + b^2 \end{aligned}",
    r"a \equiv b \pmod{n} \quad \forall x \in X\ \exists y \notin Y",
    r"A \xrightarrow{f} B \xleftarrow[g]{h} C \mapsto D \hookrightarrow E",
    r"\prod_{i=1}^{n} \bigcup_{j} \bigoplus \iint \iiint_V",
    r"\alpha\beta\gamma\delta\epsilon\varepsilon\zeta\eta\theta\vartheta\iota\kappa\lambda\mu\nu\xi\pi\rho\sigma\tau\upsilon\phi\varphi\chi\psi\omega",
    r"\Gamma\Delta\Theta\Lambda\Xi\Pi\Sigma\Upsilon\Phi\Psi\Omega\ \nabla\partial\infty\hbar\ell\Re\Im\aleph",
    r"\cancel{x} + \not= + \boxed{x = 1} + \color{red}{R} + \textcolor{blue}{B}",
    r"\begin{array}{c|cc} & 0 & 1 \\ \hline 0 & 0 & 1 \\ 1 & 1 & 0 \end{array}",
    r"\left\lVert \mathbf{x} \right\rVert_2 = \sqrt{\langle x, x \rangle} \le \lfloor y \rfloor \lceil z \rceil",
    r"\big( \Big( \bigg( \Bigg( x \Bigg) \bigg) \Big) \big)",
    r"i\hbar\frac{\partial}{\partial t}\Psi(\mathbf{r},t) = \hat{H}\Psi(\mathbf{r},t)",
    r"\frac{1}{1+\frac{1}{1+\frac{1}{1+x}}} + \tfrac{1}{2} + \dfrac{1}{2}",
    r"\overset{!}{=} \underset{x}{\operatorname{argmin}} \stackrel{\text{def}}{=} \sum_{\substack{i<j \\ j<k}} a_{ijk}",
    r"3.14 \times 10^{-5}, 1{,}000 \div 2 \cdot 4 \ne 50\% \;\$5",
    r"\text{価格} = 5\,€ \text{ and } été",
    r"\log_2 n + \ln x + \gcd(a,b) + \det A + \arcsin x",
    r"a \over b",
    r"\begin{matrix}a\over b&c\\d&{e\choose f}\\\end{matrix}",
];

/// Set `MATH_SHEET` to a folder to look at the samples.
#[test]
fn samples_are_drawn() {
    let mut printer = Printer::new();
    let folder = std::env::var_os("MATH_SHEET").map(std::path::PathBuf::from);
    for (i, source) in SAMPLES.iter().enumerate() {
        let picture = printer.picture(source, true, 14.0, 2000.0).unwrap_or_else(|| panic!("{source}: {:?}", problem(source)));
        assert!(picture.size.x > 5.0 && picture.size.y > 5.0, "{source}");
        assert!(picture.depth > 0.0 && picture.depth < picture.size.y, "{source}");
        let image = image::load_from_memory(&picture.png).unwrap().to_rgba8();
        assert!(image.pixels().any(|p| p.0[3] > 200), "{source} shows nothing");
        // Nothing is cut off at the edges of the picture.
        let (w, h) = image.dimensions();
        for (x, y, p) in image.enumerate_pixels() {
            assert!((x > 0 && y > 0 && x + 1 < w && y + 1 < h) || p.0[3] == 0, "{source} is cut off at {x},{y} of {w}x{h}");
        }
        if let Some(folder) = &folder {
            std::fs::write(folder.join(format!("{i:02}.png")), &picture.png).unwrap();
        }
    }
}

#[test]
fn every_symbol_is_in_order_and_in_the_font() {
    assert!(symbols::SYMBOLS.windows(2).all(|w| w[0].0 < w[1].0), "found by a binary search");
    for (name, c, _) in symbols::SYMBOLS {
        assert!(layout::has(c), "\\{name} {c}");
        assert_eq!(problem(&format!("\\{name}")), None, "\\{name}");
    }
}

/// Sources made to be slow or deep: they are read, or refused, in no time.
#[test]
fn hostile_sources_are_quick_and_never_crash() {
    let n = MAX_SOURCE;
    let fill = |part: &str| part.repeat(n / part.len());
    let around = |open: &str, close: &str| {
        let times = n / (open.len() + close.len());
        open.repeat(times) + &close.repeat(times)
    };
    let mut sources: Vec<String> = [
        "{", "}", "^", "_", "x^", "x_", "\\", "&", "\\\\", "[", "%", "~", "'", "x'", "\\left(", "\\right)", "\\frac", "\\frac1", "\\sqrt", "\\sqrt[", "\\sqrt[2]",
        "\\begin{matrix}", "\\end{matrix}", "a&", "a\\\\", "\\over", "\\text{", "\\hat", "\\not", "\\mathbb", "\\color{red}", "\\big", "\\middle|", "\\overset{a}",
        "\\binom12", "\\sum_1^2", "\\operatorname{", "\\u", "é", "\u{202e}", "\u{0}", "\u{1f600}", "\\limits", "\\hspace{9999999em}", "\\\\[9e30em]",
        "\\begin{array}{|c|}", "\\hline", "\\substack{", "\\pmod", "\\phantom{x}", "\\xrightarrow{}", "\\underbrace{x}", "x", "1", "+", "|",
    ]
    .iter()
    .map(|p| fill(p))
    .collect();
    for (open, close) in [
        ("{", "}"), ("\\frac{", "}{1}"), ("\\sqrt{", "}"), ("x^{", "}"), ("x_{", "}"), ("\\left(", "\\right)"), ("\\text{", "}"), ("\\overline{", "}"),
        ("\\begin{matrix}", "\\end{matrix}"), ("\\left(\\begin{array}{c}", "\\end{array}\\right)"), ("\\underbrace{", "}_1"), ("\\widehat{", "}"), ("\\boxed{", "}"),
    ] {
        sources.push(around(open, close));
        // As deep as is allowed, and just less.
        for times in [10, 20, 30, 40, 60] {
            sources.push(open.repeat(times) + "x" + &close.repeat(times));
        }
    }
    sources.push("x".repeat(n + 1));
    let mut slowest = (std::time::Duration::ZERO, String::new());
    for source in &sources {
        let start = std::time::Instant::now();
        if let Ok(eq) = equation(source, true, &mut |_| 0.6) {
            assert!(eq.width.is_finite() && eq.height.is_finite() && eq.depth.is_finite());
            assert!(eq.parts.len() < 60_000, "{} parts from {:.30}", eq.parts.len(), source);
        }
        slowest = slowest.max((start.elapsed(), source.chars().take(30).collect()));
    }
    assert!(slowest.0 < std::time::Duration::from_millis(1500), "{slowest:?}");
}

#[test]
fn random_latex_never_crashes() {
    let words: Vec<String> = SAMPLES
        .iter()
        .flat_map(|s| s.split_inclusive(|c: char| !c.is_ascii_alphabetic()))
        .map(String::from)
        .chain(["\\left", "\\right", "\\begin{", "\\end{", "\\\\", "&", "}", "{", "\\", "^", "_", "$", "\n", "%"].map(String::from))
        .collect();
    let mut seed = 99u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    let mut shown = 0;
    for _ in 0..20_000 {
        let source: String = (0..1 + next(14)).map(|_| words[next(words.len())].as_str()).collect();
        match equation(&source, next(2) == 0, &mut |_| 0.6) {
            Ok(eq) => {
                shown += 1;
                assert!(eq.width.is_finite() && eq.height.is_finite() && eq.depth.is_finite(), "{source}");
            }
            Err(e) => assert!(e.at <= source.len() && !e.message.is_empty(), "{source}: {e:?}"),
        }
    }
    assert!(shown > 1000, "{shown} could be shown");
}
