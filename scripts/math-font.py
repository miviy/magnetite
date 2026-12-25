#!/usr/bin/env python3
"""Makes the font that equations are drawn with, and the table of its sizes.

It is STIX Two Math (SIL Open Font License) cut down to the symbols Magnetite
knows, under a name of its own as that licence asks. The larger versions and
the parts of brackets, roots and arrows get characters of their own in the
private use area, since egui draws characters, not glyphs.

    pip install fonttools brotli
    scripts/math-font.py <stix-two-math.woff2 or .ttf>

Writes assets/math/ and src/notes/math/metrics.rs. Run it after adding to
src/notes/math/symbols.rs.
"""
import re
import sys
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.ttLib.tables._g_l_y_f import Glyph

ROOT = Path(__file__).resolve().parent.parent
MATH = ROOT / "src/notes/math"

font = TTFont(sys.argv[1])
cmap = dict(font.getBestCmap())
glyf, hmtx, math = font["glyf"], font["hmtx"], font["MATH"].table
info, variants, constants = math.MathGlyphInfo, math.MathVariants, math.MathConstants

# What is drawn without a command.
chars = set(map(chr, range(0x20, 0x7F))) | set(map(chr, range(0xA0, 0x100))) - {"\xad"}
chars |= {chr(c) for c in range(0x391, 0x3CA)} | set("ϵϑϰϕϱϖ–—‘’“”•⁄−′″‴⁗∕∣∥ıȷ⟨⟩‖")
# Letters by alphabet: bold, italic, bold italic, script, fraktur, double-struck, sans and typewriter.
for first, last in [(0x1D400, 0x1D4CF), (0x1D504, 0x1D56B), (0x1D5A0, 0x1D5D3), (0x1D670, 0x1D6A5),
                    (0x1D6A8, 0x1D755), (0x1D7CE, 0x1D7E1), (0x1D7E2, 0x1D7EB), (0x1D7F6, 0x1D7FF)]:
    chars |= set(map(chr, range(first, last + 1)))
chars |= set("ℎℬℰℱℋℐℒℳℛℯℊℴℭℌℑℜℨℂℍℕℙℚℝℤ")
table = (MATH / "symbols.rs").read_text(encoding="utf-8").split("static FUNCTIONS")[0]
for c in re.findall(r"\"\w+\", '(\\?.)', \w+\)", table):
    chars.add(c[-1])

# Characters that grow, and how many of their larger versions to keep.
TALL = "()[]{}|‖⟨⟩⌊⌋⌈⌉⟦⟧⟮⟯/\\√↑↓↕⇑⇓⇕"
BIG = "∑∏∐∫∬∭∮∯∰⋃⋂⋁⋀⨁⨂⨀⨄⨆⨌"
WIDE = "\u0302\u0303\u030C\u23DE\u23DF\u23B4\u23B5\u2190\u2192\u2194\u21D0\u21D2\u21D4\u21A6\u21A9\u21AA\u21BC\u21BD\u21C0\u21C1"
ACCENTS = "\u0300\u0301\u0302\u0303\u0304\u0306\u0307\u0308\u030A\u030C\u20D7\u20D6\u20DB"
chars |= set(TALL + BIG + WIDE + ACCENTS)

missing = sorted(c for c in chars if ord(c) not in cmap)
print("not in the font:", " ".join(f"{c} U+{ord(c):04X}" for c in missing) or "none")
chars -= set(missing)

private = {}


def char_of(glyph):
    """The character that draws `glyph`: its own, or one of the private ones."""
    for c in chars:
        if cmap[ord(c)] == glyph:
            return c
    return private.setdefault(glyph, chr(0xE000 + len(private)))


def grown(c, coverage, constructions, extent):
    """Larger versions of `c` with their sizes, and the parts of an endless one."""
    glyph = cmap[ord(c)]
    if glyph not in coverage.glyphs:
        return [], []
    made = constructions[coverage.glyphs.index(glyph)]
    sizes = [(r.VariantGlyph, r.AdvanceMeasurement) for r in made.MathGlyphVariantRecord if r.VariantGlyph != glyph]
    parts = made.GlyphAssembly.PartRecords if made.GlyphAssembly else []
    if parts and len(sizes) > 4 and extent == "tall":
        # The parts take over from there.
        sizes = [sizes[i] for i in (0, 1, 2, 4, 6)]
    elif len(sizes) > 7:
        sizes = [sizes[i] for i in (0, 1, 2, 4, 6, 8, 11)]
    return (
        [(char_of(g), size) for g, size in sizes],
        [(char_of(p.glyph), p.StartConnectorLength, p.EndConnectorLength, p.FullAdvance, p.PartFlags & 1) for p in parts],
    )


growth = []
for c in TALL + BIG:
    growth.append((c, *grown(c, variants.VertGlyphCoverage, variants.VertGlyphConstruction, "tall")))
wide = [(c, *grown(c, variants.HorizGlyphCoverage, variants.HorizGlyphConstruction, "wide")) for c in WIDE]

names = {ord(c): cmap[ord(c)] for c in chars} | {ord(c): g for g, c in private.items()}


def value(coverage, values, glyph):
    return values[coverage.glyphs.index(glyph)].Value if coverage and glyph in coverage.glyphs else None


rows = []
for code, glyph in sorted(names.items()):
    g = glyf[glyph]
    advance = hmtx[glyph][0]
    box = (g.xMin, g.xMax, g.yMax, -g.yMin) if g.numberOfContours else (0, 0, 0, 0)
    italic = info.MathItalicsCorrectionInfo
    italic = value(italic.Coverage, italic.ItalicsCorrection, glyph) or 0
    attach = info.MathTopAccentAttachment
    attach = value(attach.TopAccentCoverage, attach.TopAccentAttachment, glyph)
    if attach is None:
        attach = (box[0] + box[1]) // 2
    rows.append((code, advance, *box, italic, attach))


def literal(c):
    return f"'\\u{{{ord(c):x}}}'"


def lines(items):
    out, line = [], "   "
    for item in items:
        if len(line) + len(item) > 116:
            out.append(line)
            line = "   "
        line += f" {item},"
    return "\n".join([*out, line])


def grow_table(name, doc, items):
    body = []
    for c, sizes, parts in sorted(items, key=lambda i: i[0]):
        s = ", ".join(f"({literal(v)}, {n})" for v, n in sizes)
        p = ", ".join(f"({literal(v)}, {a}, {b}, {n}, {'true' if e else 'false'})" for v, a, b, n, e in parts)
        body.append(f"    ({literal(c)}, &[{s}], &[{p}]),")
    return f"/// {doc}\n#[rustfmt::skip]\npub(super) static {name}: [Growth; {len(body)}] = [\n" + "\n".join(body) + "\n];\n"


wanted = """AxisHeight FractionRuleThickness FractionNumeratorShiftUp FractionNumeratorDisplayStyleShiftUp
FractionDenominatorShiftDown FractionDenominatorDisplayStyleShiftDown FractionNumeratorGapMin
FractionNumDisplayStyleGapMin FractionDenominatorGapMin FractionDenomDisplayStyleGapMin StackTopShiftUp
StackTopDisplayStyleShiftUp StackBottomShiftDown StackBottomDisplayStyleShiftDown StackGapMin
StackDisplayStyleGapMin SubscriptShiftDown SubscriptTopMax SubscriptBaselineDropMin SuperscriptShiftUp
SuperscriptShiftUpCramped SuperscriptBottomMin SuperscriptBaselineDropMax SubSuperscriptGapMin
SuperscriptBottomMaxWithSubscript SpaceAfterScript UpperLimitGapMin
 RadicalVerticalGap RadicalDisplayStyleVerticalGap RadicalRuleThickness
RadicalKernBeforeDegree RadicalKernAfterDegree AccentBaseHeight""".split()
consts = "\n".join(
    f"pub(super) const {re.sub(r'(?<!^)(?=[A-Z])', '_', n).upper()}: f32 = {getattr(constants, n).Value / 1000:.3f};" for n in wanted
)
consts += f"\npub(super) const RADICAL_DEGREE_RAISE: f32 = {constants.RadicalDegreeBottomRaisePercent / 100:.2f};"
(MATH / "metrics.rs").write_text(
    f"""//! Sizes of the math font's characters, in thousandths of its size. Written by
//! `scripts/math-font.py`; don't edit it by hand.

/// A character that grows: its larger versions with their sizes, and the parts
/// an endless one is put together from, bottom to top or left to right (how
/// much of the start and of the end may overlap, the size, and whether it
/// repeats).
pub(super) type Growth = (char, &'static [(char, i16)], &'static [(char, i16, i16, i16, bool)]);

{consts}

type Glyph = (char, i16, i16, i16, i16, i16, i16, i16);

/// Character, advance, left and right edge, height, depth, italic correction
/// and where an accent goes, by character.
#[rustfmt::skip]
pub(super) static GLYPHS: [Glyph; {len(rows)}] = [
{lines(f"({literal(chr(r[0]))}, {', '.join(map(str, r[1:]))})" for r in rows)}
];

{grow_table("TALLER", "Brackets, roots and large operators, by height.", growth)}
{grow_table("WIDER", "Accents, braces and arrows, by width.", wide)}""",
    encoding="utf-8",
)

# What stands for a whole equation in a line of text: nothing, one size wide.
# The private ones tell the equations of a page apart (see src/notes/math/draw.rs).
STANDS_FOR = [0xFFFC, *range(0xFFA00, 0xFFE00)]
font.setGlyphOrder([*font.getGlyphOrder(), "equation"])
glyf["equation"] = Glyph()
hmtx["equation"] = (1000, 0)

# The font itself.
for t in font["cmap"].tables:
    if t.isUnicode():
        t.cmap.update({ord(c): g for g, c in private.items() if t.format == 12 or ord(c) < 0x10000})
        t.cmap.update({c: "equation" for c in STANDS_FOR if t.format == 12 or c < 0x10000})
options = subset.Options()
options.layout_features = []
options.drop_tables += ["MATH", "GDEF", "GPOS", "GSUB", "gasp"]
options.recalc_bounds = True
options.hinting = False
options.name_IDs = [0, 13, 14]
options.notdef_outline = False
options.glyph_names = False
cut = subset.Subsetter(options)
cut.populate(unicodes=[*names, *STANDS_FOR])
cut.subset(font)
name = font["name"]
for i, text in {1: "Magnetite Math", 2: "Regular", 3: "Magnetite Math", 4: "Magnetite Math", 6: "MagnetiteMath-Regular"}.items():
    name.setName(text, i, 3, 1, 0x409)
font.flavor = None
font["head"].modified = font["head"].created
font.recalcTimestamp = False
target = ROOT / "assets/math/magnetite-math.ttf"
target.parent.mkdir(parents=True, exist_ok=True)
font.save(target)
print(len(rows), "characters,", len(private), "of them private,", target.stat().st_size, "bytes")
