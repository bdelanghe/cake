//! The drawings of the cake shop pages: cakes, slices, bakers, arrows and the sprinkles behind
//! everything. A cake is built from a hash of its name, the way a game builds a character: how
//! many tiers, the colour of each sponge, the filling, what sits on top, a plate or a stand, where
//! the sprinkles fall. The same name always gives the same cake, and every cake is one family:
//! the same outline, the same icing, the same rainbow inside.
//!
//! A cake is really sliced. Every served slice is a piece gone from the top tier: the cut goes
//! through the cake, and the two cut faces show the rainbow layers of the cake mark. The slices
//! still in the cake are scored on the icing with dashed lines. So a cake nobody has cut is
//! whole, a cake with a plan is scored, and a cake being served is open.
//!
//! Every drawing is decoration (`aria-hidden`): the words beside it, seen or only heard, carry
//! every fact, and a state is a shape (a gap, a dashed line, a plate and a fork) before it is a
//! colour. Colours are the page's own tokens. Outlines are `--on-layer`, the ink that does not
//! change with the theme, so a drawing reads the same on the light page and the dark one.

use std::f64::consts::PI;

/// Where one slice of a plan stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SliceState {
    /// an open pull request on GitHub: out of the cake, on a plate with a fork
    Served,
    /// in the plan, not served: still in the cake, scored on the icing
    Planned,
}

const INK: &str = "var(--on-layer)";
const CREAM: &str = "var(--cream)";
const SPONGE: [&str; 6] = [
    "var(--sponge)",
    "var(--bake)",
    "var(--wip)",
    "var(--serve)",
    "var(--fridge)",
    "var(--iced)",
];
const FILLING: [&str; 4] = ["var(--wip)", "var(--cream)", "var(--bad-chip)", "var(--serve)"];
const SPRINKLE: [&str; 5] = [
    "var(--wip)",
    "var(--iced)",
    "var(--fridge)",
    "var(--pin)",
    "var(--serve)",
];
/// The layers inside every cake, top to bottom: the cake mark's own rainbow.
const RAINBOW: [&str; 6] = [
    "var(--wip)",
    "var(--bake)",
    "var(--pin)",
    "var(--iced)",
    "var(--fridge)",
    "var(--serve)",
];

/// The most score lines drawn on a top: past this they are too close to tell apart, and the
/// words beside the drawing still name every slice.
pub const SCORES_MAX: usize = 24;

/// The most pieces seen leaving a cake, and the most slices seen landing on their plates: past
/// this the gap is cut into this many pieces, and the later slices are on their plates already.
pub const PIECES_MAX: usize = 6;

/// A stable hash of a name (FNV-1a, then a finishing mix so every bit of the result depends on
/// every byte). Not a digest of anything secret: it only has to give each name its own cake.
pub(crate) fn hash(name: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^= h >> 33;
    h
}

/// What one cake looks like, apart from its slices.
pub struct Look {
    tiers: usize,
    sponge: [&'static str; 3],
    filling: &'static str,
    topping: u64,
    stand: bool,
    seed: u64,
    epic: bool,
}

impl Look {
    /// The cake of `name` (a repository, `owner/name`): one or two tiers.
    pub fn of(name: &str) -> Look {
        let h = hash(name);
        let pick = |shift: u32, n: u64| ((h >> shift) % n) as usize;
        Look {
            tiers: 1 + pick(0, 2),
            sponge: [SPONGE[pick(8, 6)], SPONGE[pick(16, 6)], SPONGE[pick(24, 6)]],
            filling: FILLING[pick(32, 4)],
            topping: (h >> 40) % 5,
            stand: pick(48, 2) == 1,
            seed: h,
            epic: false,
        }
    }

    /// The same cake at its grandest, for the cake of the day: three tiers on a stand, a crown on
    /// top, a heart on its middle tier and sparkles all around. Only the cake of the day gets
    /// the crown.
    pub fn epic(name: &str) -> Look {
        Look {
            tiers: 5,
            stand: true,
            epic: true,
            ..Look::of(name)
        }
    }
}

/// One tier: the half-widths of its top, and the height of its top and of its foot.
struct Tier {
    rx: f64,
    ry: f64,
    top: f64,
    bot: f64,
}

/// The tiers of a cake, bottom first. All stand on the plate at the same place.
fn tiers(n: usize) -> Vec<Tier> {
    let t = |rx: f64, ry: f64, top: f64, bot: f64| Tier { rx, ry, top, bot };
    match n {
        1 => vec![t(50.0, 14.0, 52.0, 90.0)],
        2 => vec![t(50.0, 14.0, 66.0, 90.0), t(36.0, 11.0, 42.0, 64.0)],
        3 => vec![
            t(50.0, 14.0, 70.0, 90.0),
            t(37.0, 11.0, 50.0, 68.0),
            t(25.0, 8.0, 31.0, 48.0),
        ],
        _ => vec![
            t(50.0, 14.0, 76.0, 92.0),
            t(43.0, 12.0, 62.0, 78.0),
            t(35.0, 10.0, 48.0, 64.0),
            t(27.0, 8.0, 36.0, 50.0),
            t(18.0, 6.0, 25.0, 38.0),
        ],
    }
}

/// The odd things stuck on the cake of the day, in the words the page's text description uses.
pub const ODDITIES: &str = "a heart, an eyeball, a lightning bolt, a flag, a crescent moon and a lollipop";

/// The oddities of the cake of the day (the heart is drawn with the tiers): all at fixed places
/// round the five tiers, so they never cover the crown or the cut. Nothing for fewer tiers.
fn oddities(all: &[Tier]) -> String {
    let mut s = String::new();
    if all.len() < 5 {
        return s;
    }
    // an eyeball on the front of the middle tier
    let m = &all[2];
    let (ex, ey) = (CX, m.top + m.ry + 5.0);
    s += &format!(
        "<circle cx=\"{}\" cy=\"{}\" r=\"6.5\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2\"/><circle cx=\"{}\" cy=\"{}\" r=\"3\" fill=\"var(--fridge)\" stroke=\"{INK}\" stroke-width=\"1.5\"/><circle cx=\"{}\" cy=\"{}\" r=\"1.3\" fill=\"{INK}\"/>",
        n(ex),
        n(ey),
        n(ex + 1.5),
        n(ey + 0.5),
        n(ex + 2.0),
        n(ey + 0.8)
    );
    // a lightning bolt beside the cake, left
    s += &format!(
        "<polygon points=\"14,52 6,74 13,74 9,92 24,66 16,66 21,52\" fill=\"var(--pin)\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>"
    );
    // a flag on a pole, right
    s += &format!(
        "<path d=\"M108 40 V92\" stroke=\"{INK}\" stroke-width=\"2.5\" stroke-linecap=\"round\"/><path d=\"M108 42 L119 47 L108 53 Z\" fill=\"var(--bad-chip)\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>"
    );
    // a crescent moon, top left
    s += &format!(
        "<path d=\"M26 5 A10 10 0 1 0 34 21 A12 12 0 0 1 26 5 Z\" fill=\"var(--serve)\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>"
    );
    // a lollipop in the second tier from the top, leaning right
    let p = &all[3];
    s += &format!(
        "<path d=\"M{} {} L{} {}\" stroke=\"{INK}\" stroke-width=\"2.5\" stroke-linecap=\"round\"/><circle cx=\"{}\" cy=\"{}\" r=\"6\" fill=\"var(--wip)\" stroke=\"{INK}\" stroke-width=\"2\"/><path d=\"M{} {} a3 3 0 1 1 3 3 a1.5 1.5 0 1 1 -1.5 -1.5\" fill=\"none\" stroke=\"{CREAM}\" stroke-width=\"1.4\" stroke-linecap=\"round\"/>",
        n(CX + p.rx * 0.5),
        n(p.top + p.ry + 2.0),
        n(CX + p.rx * 0.5 + 6.0),
        n(p.top - 4.0),
        n(CX + p.rx * 0.5 + 6.0),
        n(p.top - 8.0),
        n(CX + p.rx * 0.5 + 3.0),
        n(p.top - 8.0)
    );
    s
}


const CX: f64 = 60.0;

fn n(x: f64) -> String {
    format!("{x:.1}")
}

/// The point of a tier's rim at angle `a` (0 is the right, a quarter turn is the front), `down`
/// below the top.
fn rim(t: &Tier, a: f64, down: f64) -> (f64, f64) {
    (CX + t.rx * a.cos(), t.top + down + t.ry * a.sin())
}

/// A four-pointed sparkle at (`x`, `y`), `r` from centre to point.
fn sparkle(x: f64, y: f64, r: f64) -> String {
    let k = r * 0.3;
    format!(
        "<path class=\"sparkle\" d=\"M{} {} L{} {} L{} {} L{} {} L{} {} L{} {} L{} {} L{} {} Z\" fill=\"var(--pin)\" stroke=\"{INK}\" stroke-width=\"1.5\" stroke-linejoin=\"round\"/>",
        n(x),
        n(y - r),
        n(x + k),
        n(y - k),
        n(x + r),
        n(y),
        n(x + k),
        n(y + k),
        n(x),
        n(y + r),
        n(x - k),
        n(y + k),
        n(x - r),
        n(y),
        n(x - k),
        n(y - k)
    )
}

/// A heart, its top dip at (`x`, `y`), `r` its half-width.
fn heart(x: f64, y: f64, r: f64, fill: &str) -> String {
    format!(
        "<path d=\"M{} {} C{} {} {} {} {} {} C{} {} {} {} {} {} Z\" fill=\"{fill}\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>",
        n(x),
        n(y),
        n(x - r * 0.9),
        n(y - r * 1.1),
        n(x - r * 2.0),
        n(y + r * 0.3),
        n(x),
        n(y + r * 1.7),
        n(x + r * 2.0),
        n(y + r * 0.3),
        n(x + r * 0.9),
        n(y - r * 1.1),
        n(x),
        n(y)
    )
}

/// What sits on top, standing on (`CX`, `y`).
fn topping(kind: u64, y: f64) -> String {
    match kind {
        0 => format!(
            "<path d=\"M{CX} {y0} q3 -6 7 -7\" fill=\"none\" stroke=\"{CREAM}\" stroke-width=\"4.5\" stroke-linecap=\"round\"/><path d=\"M{CX} {y0} q3 -6 7 -7\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linecap=\"round\"/><circle cx=\"{CX}\" cy=\"{}\" r=\"5.5\" fill=\"var(--bad-chip)\" stroke=\"{INK}\" stroke-width=\"2.5\"/>",
            n(y - 4.0),
            y0 = n(y - 9.0)
        ),
        1 => {
            let mut s = String::new();
            for dx in [-9.0, 0.0, 9.0] {
                s += &format!(
                    "<rect x=\"{}\" y=\"{}\" width=\"3\" height=\"10\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.5\"/><circle cx=\"{}\" cy=\"{}\" r=\"2.5\" fill=\"var(--bake)\" stroke=\"{INK}\" stroke-width=\"1.5\"/>",
                    n(CX + dx - 1.5),
                    n(y - 11.0),
                    n(CX + dx),
                    n(y - 14.0)
                );
            }
            s
        }
        2 => format!(
            "<path d=\"M54 {} Q60 {} 66 {} Q64 {} 60 {} Q56 {} 54 {} Z\" fill=\"var(--bad-chip)\" stroke=\"{INK}\" stroke-width=\"2.5\" stroke-linejoin=\"round\"/><circle cx=\"{CX}\" cy=\"{}\" r=\"2.5\" fill=\"var(--iced)\" stroke=\"{INK}\" stroke-width=\"1.5\"/>",
            n(y - 8.0),
            n(y - 14.0),
            n(y - 8.0),
            n(y + 1.0),
            n(y + 2.0),
            n(y + 1.0),
            n(y - 8.0),
            n(y - 11.0)
        ),
        3 => {
            // a five-pointed star
            let mut pts = String::new();
            for i in 0..10 {
                let r = if i % 2 == 0 { 7.5 } else { 3.2 };
                let a = PI * (f64::from(i) / 5.0) - PI / 2.0;
                pts += &format!("{},{} ", n(CX + r * a.cos()), n(y - 6.0 + r * a.sin()));
            }
            format!(
                "<polygon points=\"{}\" fill=\"var(--pin)\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>",
                pts.trim_end()
            )
        }
        _ => heart(CX, y - 9.0, 4.0, "var(--wip)"),
    }
}

/// The crown of the cake of the day, standing on (`CX`, `y`).
fn crown(y: f64) -> String {
    let mut s = format!(
        "<path d=\"M49 {} L47 {} L53.5 {} L60 {} L66.5 {} L73 {} L71 {} Z\" fill=\"var(--pin)\" stroke=\"{INK}\" stroke-width=\"2.5\" stroke-linejoin=\"round\"/>",
        n(y),
        n(y - 12.0),
        n(y - 6.0),
        n(y - 15.0),
        n(y - 6.0),
        n(y - 12.0),
        n(y)
    );
    for (x, dy, fill) in [(47.0, 12.0, "var(--wip)"), (60.0, 15.0, "var(--fridge)"), (73.0, 12.0, "var(--wip)")] {
        s += &format!(
            "<circle cx=\"{}\" cy=\"{}\" r=\"2.6\" fill=\"{fill}\" stroke=\"{INK}\" stroke-width=\"1.5\"/>",
            n(x),
            n(y - dy)
        );
    }
    s
}

/// The icing that hangs over the front of a tier, from angle `from` round the front to `to`
/// (both between 0 and a half turn): scallops along the rim.
fn drips(t: &Tier, from: f64, to: f64) -> String {
    let span = to - from;
    if span < 0.2 {
        return String::new();
    }
    let steps = ((span / (PI / 7.0)).round() as usize).max(1);
    let (x0, y0) = rim(t, to, 0.0);
    let mut d = format!("M{} {}", n(x0), n(y0));
    for k in 1..=steps {
        // from the left end back to the right, each scallop hanging below the rim
        let a = to - span * (k as f64) / (steps as f64);
        let (x, y) = rim(t, a, 0.0);
        let r = t.rx * (span / (steps as f64)) * 0.55;
        d += &format!(" A{} {} 0 0 0 {} {}", n(r), n(r * 1.25), n(x), n(y));
    }
    d += &format!(" A{} {} 0 0 1 {} {} Z", n(t.rx), n(t.ry), n(x0), n(y0));
    format!("<path d=\"{d}\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>")
}

/// The front of a tier from angle `from` to `to` (both between 0 and a half turn): its sponge,
/// its line of filling, its sprinkles.
fn side(t: &Tier, from: f64, to: f64, sponge: &str, filling: &str, seed: u64) -> String {
    if to - from < 0.02 {
        return String::new();
    }
    let h = t.bot - t.top;
    let (ax, ay) = rim(t, from, 0.0);
    let (bx, by) = rim(t, to, 0.0);
    let mut s = format!(
        "<path d=\"M{} {} A{} {} 0 0 1 {} {} V{} A{} {} 0 0 0 {} {} Z\" fill=\"{sponge}\" stroke=\"{INK}\" stroke-width=\"2.5\" stroke-linejoin=\"round\"/>",
        n(ax),
        n(ay),
        n(t.rx),
        n(t.ry),
        n(bx),
        n(by),
        n(by + h),
        n(t.rx),
        n(t.ry),
        n(ax),
        n(ay + h)
    );
    let inset = 0.04_f64.min((to - from) / 4.0);
    let (fx, fy) = rim(t, from + inset, h * 0.55);
    let (gx, gy) = rim(t, to - inset, h * 0.55);
    s += &format!(
        "<path d=\"M{} {} A{} {} 0 0 1 {} {}\" fill=\"none\" stroke=\"{filling}\" stroke-width=\"4\"/>",
        n(fx),
        n(fy),
        n(t.rx),
        n(t.ry),
        n(gx),
        n(gy)
    );
    // capsule sprinkles, where the hash lets them fall
    for k in 0..5u32 {
        let bits = seed >> (k * 5);
        let a = PI * (0.12 + 0.19 * f64::from(k));
        if a < from + 0.12 || a > to - 0.12 {
            continue;
        }
        let down = if bits & 1 == 0 { h * 0.28 } else { h * 0.8 };
        let (x, y) = rim(t, a, down);
        let tilt = if bits & 2 == 0 { 1.6 } else { -1.6 };
        s += &format!(
            "<path d=\"M{} {} L{} {}\" stroke=\"{}\" stroke-width=\"2.4\" stroke-linecap=\"round\"/>",
            n(x - 1.8),
            n(y - tilt),
            n(x + 1.8),
            n(y + tilt),
            SPRINKLE[((bits >> 2) % 5) as usize]
        );
    }
    s
}

/// One cut face of a tier, from its centre out to the rim at angle `a`: the rainbow inside.
fn cut_face(t: &Tier, a: f64) -> String {
    let h = t.bot - t.top;
    let band = h / (RAINBOW.len() as f64);
    let mut s = String::new();
    for (k, colour) in RAINBOW.iter().enumerate() {
        let (y0, y1) = (band * (k as f64), band * ((k + 1) as f64));
        let (x, y) = rim(t, a, 0.0);
        s += &format!(
            "<path class=\"layer\" d=\"M{CX} {} L{} {} L{} {} L{CX} {} Z\" fill=\"{colour}\"/>",
            n(t.top + y0),
            n(x),
            n(y + y0),
            n(x),
            n(y + y1),
            n(t.top + y1)
        );
    }
    let (x, y) = rim(t, a, 0.0);
    s + &format!(
        "<path d=\"M{CX} {} L{} {} L{} {} L{CX} {} Z\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"2.5\" stroke-linejoin=\"round\"/>",
        n(t.top),
        n(x),
        n(y),
        n(x),
        n(y + h),
        n(t.bot)
    )
}

/// A cake with `look`, sliced as `slices` says: every served slice is a piece gone from the top
/// tier (at most seven tenths of it, so there is always cake left), and the planned ones are
/// scored on the icing. No slices at all is a whole, unscored cake. `class` is the drawing's CSS
/// class.
pub fn cake_svg(slices: &[SliceState], look: &Look, class: &str) -> String {
    let mut s = format!(
        "<svg class=\"{class}\" viewBox=\"0 0 120 120\" aria-hidden=\"true\" focusable=\"false\">"
    );
    if look.epic {
        for (x, y, r) in [
            (9.0, 26.0, 6.0),
            (110.0, 16.0, 5.0),
            (116.0, 70.0, 3.0),
            (108.0, 56.0, 6.0),
            (4.0, 40.0, 3.5),
            (94.0, 34.0, 3.5),
            (30.0, 44.0, 3.0),
            (100.0, 78.0, 4.0),
            (40.0, 12.0, 3.0),
            (82.0, 12.0, 4.5),
            (114.0, 90.0, 3.5),
            (4.0, 100.0, 4.0),
            (92.0, 54.0, 3.0),
            (70.0, 4.0, 3.0),
        ] {
            s += &sparkle(x, y, r);
        }
    }
    if look.stand {
        s += &format!(
            "<path d=\"M50 100 L43 117 H77 L70 100 Z\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2.5\" stroke-linejoin=\"round\"/>"
        );
    }
    s += &format!(
        "<ellipse cx=\"60\" cy=\"96\" rx=\"57\" ry=\"15\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2.5\"/>"
    );
    let all = tiers(look.tiers);
    let last = all.len() - 1;
    // three sponges, cycled up a cake of more tiers
    let sponge = |i: usize| look.sponge[i % 3];
    let filling_of = |i: usize| if look.filling == sponge(i) { CREAM } else { look.filling };
    // the tiers under the top one: whole
    for (i, t) in all.iter().enumerate().take(last) {
        s += &side(t, 0.0, PI, sponge(i), filling_of(i), look.seed >> (i * 11));
        s += &format!(
            "<ellipse cx=\"{CX}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2.5\"/>",
            n(t.top),
            n(t.rx),
            n(t.ry)
        );
        s += &drips(t, 0.0, PI);
        if look.epic && i == 1 {
            s += &heart(CX, t.top + t.ry + 4.0, 3.2, "var(--bad-chip)");
        }
    }
    // the top tier: sliced
    let t = &all[last];
    let total = slices.len();
    let served = slices.iter().filter(|x| **x == SliceState::Served).count();
    // half the angle of the gap, which faces a little right of the front
    let half = if served == 0 || total == 0 {
        0.0
    } else {
        (PI * (served as f64) / (total as f64)).clamp(0.36, PI * 0.7)
    };
    let centre = PI * 0.42;
    let (a0, a1) = (centre - half, centre + half);
    if half == 0.0 {
        s += &side(t, 0.0, PI, sponge(last), filling_of(last), look.seed >> (last * 11));
        s += &format!(
            "<ellipse cx=\"{CX}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2.5\"/>",
            n(t.top),
            n(t.rx),
            n(t.ry)
        );
        s += &drips(t, 0.0, PI);
    } else {
        // the two cut faces, the one further back first, then what is left of the front
        let mut faces = [a0, a1];
        if a0.sin() > a1.sin() {
            faces.swap(0, 1);
        }
        for a in faces {
            s += &cut_face(t, a);
        }
        s += &side(t, 0.0, a0.min(PI), sponge(last), filling_of(last), look.seed >> (last * 11));
        s += &side(t, a1.max(0.0), PI, sponge(last), filling_of(last), look.seed >> (last * 11 + 7));
        let (x0, y0) = rim(t, a0, 0.0);
        let (x1, y1) = rim(t, a1, 0.0);
        let large = if 2.0 * PI - 2.0 * half > PI { 1 } else { 0 };
        s += &format!(
            "<path d=\"M{CX} {} L{} {} A{} {} 0 {large} 1 {} {} Z\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2.5\" stroke-linejoin=\"round\"/>",
            n(t.top),
            n(x1),
            n(y1),
            n(t.rx),
            n(t.ry),
            n(x0),
            n(y0)
        );
        s += &drips(t, 0.0, a0.min(PI));
        s += &drips(t, a1.max(0.0), PI);
    }
    // the slices still in the cake: scored on the icing, a dashed line between each two
    let planned = (total - served).min(SCORES_MAX);
    if planned > 1 {
        let left = 2.0 * PI - 2.0 * half;
        let cuts = if half == 0.0 { planned } else { planned - 1 };
        for k in 0..cuts {
            let a = if half == 0.0 {
                left * (k as f64) / (planned as f64) - PI / 2.0
            } else {
                a1 + left * ((k + 1) as f64) / (planned as f64)
            };
            let (x, y) = rim(t, a, 0.0);
            s += &format!(
                "<path class=\"score\" d=\"M{CX} {} L{} {}\" stroke=\"{INK}\" stroke-width=\"1.5\" stroke-dasharray=\"3 2.5\" stroke-linecap=\"round\"/>",
                n(t.top),
                n(x),
                n(y)
            );
        }
    }
    // the served pieces, each drawn in its place in the gap and hidden at rest. For a reader who
    // has not asked for stillness the page slides each one out, so the cake is seen being cut;
    // its way out (`--dx`, `--dy`) and its turn (`--i`) are written on it.
    if half > 0.0 {
        let count = served.min(PIECES_MAX);
        let mut pieces: Vec<(f64, String)> = vec![];
        for i in 0..count {
            let q0 = a0 + 2.0 * half * (i as f64) / (count as f64);
            let q1 = a0 + 2.0 * half * ((i + 1) as f64) / (count as f64);
            let mid = (q0 + q1) / 2.0;
            let (f0, f1) = (q0.max(0.0), q1.min(PI));
            let (x0, y0) = rim(t, q0, 0.0);
            let (x1, y1) = rim(t, q1, 0.0);
            let mut p = format!(
                "<g class=\"piece\" style=\"--i:{i};--dx:{}px;--dy:{}px\">",
                n(mid.cos() * t.rx * 0.4),
                n(mid.sin() * t.ry * 0.8 + 8.0)
            );
            p += &side(t, f0, f1, sponge(last), filling_of(last), look.seed >> (3 + i * 4));
            p += &format!(
                "<path d=\"M{CX} {} L{} {} A{} {} 0 0 1 {} {} Z\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2.5\" stroke-linejoin=\"round\"/>",
                n(t.top),
                n(x0),
                n(y0),
                n(t.rx),
                n(t.ry),
                n(x1),
                n(y1)
            );
            p += &drips(t, f0, f1);
            pieces.push((mid.sin(), p + "</g>"));
        }
        // the pieces further back first, so a nearer one covers them
        pieces.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, p) in pieces {
            s += &p;
        }
    }
    // what sits on top: on the icing at the back, clear of the gap
    let y = t.top - t.ry * 0.35;
    if look.epic {
        s += &oddities(&all);
    }
    s += &if look.epic { crown(y) } else { topping(look.topping, y) };
    s + "</svg>"
}

/// One slice of the cake with `look`, cut and seen from the side with its rainbow inside. A
/// served slice is on a plate with a fork beside it; a planned one has a dashed outline and no
/// plate, because it has not left the cake.
pub fn slice_svg(state: SliceState, look: &Look) -> String {
    let mut s = String::from(
        "<svg class=\"slice-art\" viewBox=\"0 0 72 56\" aria-hidden=\"true\" focusable=\"false\">",
    );
    let dash = if state == SliceState::Served { "" } else { " stroke-dasharray=\"4 3\"" };
    if state == SliceState::Served {
        s += &format!(
            "<ellipse class=\"plate\" cx=\"31\" cy=\"47\" rx=\"30\" ry=\"7\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2.5\"/>"
        );
        // the fork: drawn twice, a cream edge under the ink, so it shows on the dark page too
        s += "<g class=\"fork\">";
        for (colour, width) in [(CREAM, "5"), (INK, "2.2")] {
            s += &format!(
                "<path d=\"M66 22 V50 M62.5 10 V19 Q62.5 22 66 22 Q69.5 22 69.5 19 V10 M66 10 V19\" fill=\"none\" stroke=\"{colour}\" stroke-width=\"{width}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>"
            );
        }
        s += "</g>";
    }
    // the slice itself, as one group: the page drops a served one onto its plate
    s += "<g class=\"wedge\">";
    // the cut face: six layers between the top edge (6,24)-(54,17) and the foot (6,45)-(54,41)
    let bands = RAINBOW.len() as f64;
    for (k, colour) in RAINBOW.iter().enumerate() {
        let (f0, f1) = ((k as f64) / bands, ((k + 1) as f64) / bands);
        s += &format!(
            "<path class=\"layer\" d=\"M6 {} L54 {} L54 {} L6 {} Z\" fill=\"{colour}\"/>",
            n(24.0 + 21.0 * f0),
            n(17.0 + 24.0 * f0),
            n(17.0 + 24.0 * f1),
            n(24.0 + 21.0 * f1)
        );
    }
    s += &format!(
        "<path d=\"M6 24 L54 17 V41 L6 45 Z\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"2.5\" stroke-linejoin=\"round\"{dash}/>"
    );
    // the icing on top, in the cake's own sponge colour at its edge
    s += &format!(
        "<path d=\"M6 24 L36 8 L54 17 Z\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2.5\" stroke-linejoin=\"round\"{dash}/><circle cx=\"34\" cy=\"15\" r=\"3.2\" fill=\"{}\" stroke=\"{INK}\" stroke-width=\"1.5\"/>",
        look.sponge[0]
    );
    s + "</g></svg>"
}

/// A baker: a round face under a chef's hat, its colour from a hash of the baker's name.
pub fn baker_svg(name: &str) -> String {
    let h = hash(name);
    let face = SPONGE[(h % 6) as usize];
    let cheeks = if (h >> 8) % 2 == 0 { "var(--wip)" } else { "var(--bad-chip)" };
    format!(
        "<svg class=\"baker-art\" viewBox=\"0 0 32 32\" aria-hidden=\"true\" focusable=\"false\"><circle cx=\"16\" cy=\"21\" r=\"9\" fill=\"{face}\" stroke=\"{INK}\" stroke-width=\"2\"/><path d=\"M9 13 Q5 12 6 8 Q7 4 11 5 Q13 1 17 2.5 Q21 1 22.5 5 Q27 4.5 26.5 9 Q26.5 12.5 23 13 Z\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/><circle cx=\"12.6\" cy=\"20\" r=\"1.3\" fill=\"{INK}\"/><circle cx=\"19.4\" cy=\"20\" r=\"1.3\" fill=\"{INK}\"/><circle cx=\"10.5\" cy=\"23.5\" r=\"1.6\" fill=\"{cheeks}\"/><circle cx=\"21.5\" cy=\"23.5\" r=\"1.6\" fill=\"{cheeks}\"/><path d=\"M13 24.5 Q16 27.5 19 24.5\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"1.6\" stroke-linecap=\"round\"/></svg>"
    )
}

/// The arrow on a rotary's button: pointing on (`next`) or back.
pub fn arrow_svg(next: bool) -> String {
    let d = if next { "M9 4 L17 12 L9 20" } else { "M15 4 L7 12 L15 20" };
    format!(
        "<svg viewBox=\"0 0 24 24\" aria-hidden=\"true\" focusable=\"false\"><path d=\"{d}\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"4\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/></svg>"
    )
}

/// A plain number from design/tokens.json's `number` group (the sprinkle parameters, the tempo).
/// Read from the one token source at build time, so a drawing and the CSS cannot disagree.
pub(crate) fn token_number(name: &str) -> f64 {
    static TOKENS: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    let t = TOKENS.get_or_init(|| {
        serde_json::from_str(include_str!("../../../../design/tokens.json")).expect("design/tokens.json parses")
    });
    t["number"][name]["$value"]
        .as_f64()
        .unwrap_or_else(|| panic!("design/tokens.json has no number token {name}"))
}

/// The sprinkles scattered behind every page: one tile, repeated. Every parameter is a token
/// (`sprinkle-tile`, `-count`, `-stroke`, `-length`): the sprinkles fall down the tile in even
/// rows, each row's across and each sprinkle's turn stepped by the golden ratio so no two line
/// up or point the same way, coloured in turn from the layer colours.
pub fn sprinkles_svg() -> String {
    let side = token_number("sprinkle-tile");
    let count = token_number("sprinkle-count").max(0.0) as usize;
    let stroke = token_number("sprinkle-stroke");
    let len = token_number("sprinkle-length");
    let margin = len + stroke;
    let room = (side - 2.0 * margin).max(0.0);
    let mut tile = String::new();
    for k in 0..count {
        let across = (0.5 + k as f64 * 0.618_034).fract();
        // rows evenly spaced down the whole tile, so the gap across a seam is the same as within it
        let down = (side * (k as f64 + 0.5) / count as f64).max(margin).min(side - margin);
        let turn = (0.3 + k as f64 * 0.381_966).fract() * 2.0 * PI;
        tile += &format!(
            "<path d=\"M{} {} l{} {}\" stroke=\"{}\" stroke-width=\"{}\" stroke-linecap=\"round\"/>",
            n(margin + across * room),
            n(down),
            n(len * turn.cos()),
            n(len * turn.sin()),
            SPRINKLE[k % SPRINKLE.len()],
            n(stroke)
        );
    }
    let side = n(side);
    format!(
        "<svg class=\"sprinkles\" aria-hidden=\"true\" focusable=\"false\"><defs><pattern id=\"sprinkle-tile\" width=\"{side}\" height=\"{side}\" patternUnits=\"userSpaceOnUse\">{tile}</pattern></defs><rect width=\"100%\" height=\"100%\" fill=\"url(#sprinkle-tile)\"/></svg>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cake(served: usize, planned: usize, look: &Look) -> String {
        let mut slices = vec![SliceState::Served; served];
        slices.extend(vec![SliceState::Planned; planned]);
        cake_svg(&slices, look, "cake-art")
    }

    #[test]
    fn the_same_name_always_gives_the_same_cake() {
        assert_eq!(cake(1, 2, &Look::of("empathic/clax")), cake(1, 2, &Look::of("empathic/clax")));
        assert_eq!(baker_svg("empathic"), baker_svg("empathic"));
    }

    #[test]
    fn different_names_give_different_cakes() {
        let names = [
            "empathic/clax",
            "empathic/facto",
            "empathic/lobby",
            "empathic/pathbase",
            "empathic/toolpath",
            "empathic/takehome-bdelanghe",
            "bdelanghe/cake",
            "bdelanghe/home",
        ];
        let mut seen: Vec<String> = vec![];
        for name in names {
            let svg = cake(0, 1, &Look::of(name));
            if !seen.contains(&svg) {
                seen.push(svg);
            }
        }
        assert!(seen.len() >= 6, "{} distinct cakes of {}", seen.len(), names.len());
    }

    #[test]
    fn a_served_slice_is_a_piece_gone_and_the_cut_shows_the_rainbow() {
        for name in ["o/r", "empathic/clax", "bdelanghe/cake", "a", "b"] {
            let look = Look::of(name);
            // nothing served: a whole cake, no cut face
            assert_eq!(cake(0, 5, &look).matches("class=\"layer\"").count(), 0, "{name}");
            // served: two cut faces, six layers each, however many are served
            for served in [1, 3, 5] {
                let svg = cake(served, 5 - served, &look);
                assert_eq!(svg.matches("class=\"layer\"").count(), 12, "{name}, {served} served: {svg}");
            }
        }
    }

    #[test]
    fn the_slices_still_in_the_cake_are_scored_with_a_line_between_each_two() {
        let look = Look::of("o/r");
        let scores = |served: usize, planned: usize| cake(served, planned, &look).matches("class=\"score\"").count();
        // a whole cake: as many lines as slices (a line each side of every slice), none for one
        assert_eq!(scores(0, 0), 0);
        assert_eq!(scores(0, 1), 0);
        assert_eq!(scores(0, 4), 4);
        // an open cake: the cut faces are the outer lines
        assert_eq!(scores(2, 1), 0);
        assert_eq!(scores(2, 4), 3);
        // never more lines than can be told apart
        assert_eq!(scores(0, SCORES_MAX + 9), SCORES_MAX);
    }

    #[test]
    fn every_served_slice_is_a_piece_that_can_leave_the_cake_up_to_a_few() {
        let look = Look::of("o/r");
        let pieces = |served: usize, planned: usize| cake(served, planned, &look).matches("class=\"piece\"").count();
        // nothing served: nothing to cut out
        assert_eq!(pieces(0, 0), 0);
        assert_eq!(pieces(0, 5), 0);
        // one piece for each served slice, each with its turn and its way out
        assert_eq!(pieces(1, 4), 1);
        assert_eq!(pieces(3, 2), 3);
        let svg = cake(2, 3, &look);
        assert!(svg.contains("style=\"--i:0;--dx:") && svg.contains("style=\"--i:1;--dx:"), "{svg}");
        // never more pieces than can be watched
        assert_eq!(pieces(40, 2), PIECES_MAX);
    }

    #[test]
    fn a_served_slice_has_the_parts_the_page_moves() {
        let look = Look::of("o/r");
        let served = slice_svg(SliceState::Served, &look);
        let planned = slice_svg(SliceState::Planned, &look);
        for part in ["class=\"plate\"", "class=\"fork\"", "class=\"wedge\""] {
            assert_eq!(served.matches(part).count(), 1, "{part}: {served}");
        }
        assert!(!planned.contains("class=\"plate\"") && !planned.contains("class=\"fork\""), "{planned}");
        for svg in [&served, &planned] {
            assert_eq!(svg.matches("<g").count(), svg.matches("</g>").count(), "{svg}");
        }
    }

    #[test]
    fn a_slice_is_drawn_by_its_state_in_shape_not_only_colour() {
        let look = Look::of("o/r");
        let served = slice_svg(SliceState::Served, &look);
        let planned = slice_svg(SliceState::Planned, &look);
        // served: on a plate (an ellipse), a solid outline; planned: no plate, a dashed outline
        assert!(served.contains("<ellipse") && !served.contains("stroke-dasharray"), "{served}");
        assert!(!planned.contains("<ellipse") && planned.contains("stroke-dasharray"), "{planned}");
        for svg in [&served, &planned] {
            assert_eq!(svg.matches("class=\"layer\"").count(), 6, "{svg}");
        }
    }

    #[test]
    fn every_drawing_is_hidden_from_a_screen_reader_closed_and_made_of_numbers() {
        let look = Look::epic("o/r");
        let mut all = vec![
            slice_svg(SliceState::Served, &look),
            slice_svg(SliceState::Planned, &look),
            baker_svg("o"),
            arrow_svg(true),
            arrow_svg(false),
            sprinkles_svg(),
        ];
        for name in ["o/r", "empathic/clax", "empathic/lobby", "bdelanghe/cake", "x"] {
            for (served, planned) in [(0, 0), (0, 1), (0, 7), (1, 0), (1, 6), (7, 0), (13, 1), (40, 40)] {
                all.push(cake(served, planned, &Look::of(name)));
                all.push(cake(served, planned, &Look::epic(name)));
            }
        }
        for svg in &all {
            assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"), "{svg}");
            assert_eq!(svg.matches("<svg ").count(), 1, "{svg}");
            assert!(svg.contains("aria-hidden=\"true\""), "{svg}");
            assert!(!svg.contains("NaN") && !svg.contains("inf"), "{svg}");
        }
    }

    #[test]
    fn only_the_cake_of_the_day_has_a_crown_a_stand_and_sparkles() {
        let plain = cake(0, 1, &Look::of("o/r"));
        let epic = cake(0, 1, &Look::epic("o/r"));
        assert_eq!(plain.matches("class=\"sparkle\"").count(), 0, "{plain}");
        assert_eq!(epic.matches("class=\"sparkle\"").count(), 14, "{epic}");
        assert!(epic.contains("M50 100 L43 117"), "the stand: {epic}");
        assert!(epic.contains("M49 ") && !plain.contains("M49 "), "the crown: {epic}");
    }

    #[test]
    fn the_sprinkles_are_drawn_from_the_sprinkle_tokens() {
        let svg = sprinkles_svg();
        let side = token_number("sprinkle-tile");
        let count = token_number("sprinkle-count") as usize;
        assert_eq!(svg.matches("<path ").count(), count, "{svg}");
        assert!(svg.contains(&format!("width=\"{}\" height=\"{}\"", n(side), n(side))), "{svg}");
        assert_eq!(
            svg.matches(&format!("stroke-width=\"{}\"", n(token_number("sprinkle-stroke")))).count(),
            count,
            "{svg}"
        );
        assert!(!svg.contains("stroke=\"#") && !svg.contains("NaN"), "{svg}");
        // the whole stroke, both ends and the round cap, lies inside the tile: none is cut at a seam
        let cap = token_number("sprinkle-stroke") / 2.0;
        let inside = |v: f64| (cap..=side - cap).contains(&v);
        for path in svg.split("d=\"M").skip(1) {
            let d = path.split('"').next().unwrap().replace('l', "");
            let v: Vec<f64> = d.split(' ').map(|v| v.parse().unwrap()).collect();
            let (x, y, dx, dy) = (v[0], v[1], v[2], v[3]);
            assert!(inside(x) && inside(y) && inside(x + dx) && inside(y + dy), "{d}");
        }
        assert_eq!(svg, sprinkles_svg(), "the same every time");
    }
}
