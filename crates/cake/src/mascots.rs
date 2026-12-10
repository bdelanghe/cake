//! The cake makers: a rotating cast of the stack's mascots, each in a baker's hat, and the steps
//! of `/how` they act out.
//!
//! Who is in the cast, what each one is called, what a screen reader hears and how a callout
//! reads are data (`mascots.toml`, `how.toml`); this file only draws. A cake's cast is the members
//! its stack names (GitHub's language for the repo, or files found in it) plus the ones that are
//! always there (Twig the git branch and the cat bakers). The cake's name picks one member, so
//! one cake keeps one baker.
//!
//! Every drawing is original and only nods to its mascot (each member's `licence` says why that
//! is fine). Like every drawing in the shop, a drawing is hidden from a screen reader
//! (`aria-hidden`); the member's `alt` is said in words beside it, in its figure's caption with
//! the callout, or in its credit. The hat's little
//! wiggle runs only under `prefers-reduced-motion: no-preference`.
//!
//! The hook for the page: [`figure`] for one cake's baker, [`how_html`] for the body of `/how`.

use std::sync::OnceLock;

use serde::Deserialize;

use crate::ui::{art::hash, esc};

/// One member of the cast, as `mascots.toml` describes it.
#[derive(Deserialize, Debug)]
pub struct Member {
    pub key: String,
    pub name: String,
    pub alt: String,
    pub nod: String,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub markers: Vec<String>,
    #[serde(default)]
    pub always: bool,
    /// A head baker, shown on a bakehouse's storefront; never in a stack's cast. Which owner it
    /// heads is the operator's to say (`CAKE_HEAD_BAKERS`), not the data's.
    #[serde(default)]
    pub head: bool,
    pub licence: String,
}

#[derive(Deserialize)]
struct Cast {
    callout: String,
    member: Vec<Member>,
}

/// One step of how cake works, as `how.toml` describes it.
#[derive(Deserialize, Debug)]
pub struct Step {
    pub name: String,
    /// the cake verb (with its flags) that does the step; none when nothing does it yet
    pub verb: Option<String>,
    pub doing: String,
    pub says: String,
}

#[derive(Deserialize)]
struct How {
    cake: String,
    also: String,
    not_yet: String,
    credits: String,
    credit: String,
    step: Vec<Step>,
}

fn cast_data() -> &'static Cast {
    static C: OnceLock<Cast> = OnceLock::new();
    C.get_or_init(|| toml::from_str(include_str!("mascots.toml")).expect("mascots.toml parses"))
}

fn how_data() -> &'static How {
    static H: OnceLock<How> = OnceLock::new();
    H.get_or_init(|| toml::from_str(include_str!("how.toml")).expect("how.toml parses"))
}

/// Every member of the cast, in `mascots.toml`'s order.
pub fn cast() -> &'static [Member] {
    &cast_data().member
}

/// The steps of how cake works, in order.
pub fn steps() -> &'static [Step] {
    &how_data().step
}

impl Member {
    /// Whether a repo whose GitHub languages are `languages` and which holds `files` (paths or
    /// names) uses this member's part of the stack.
    fn in_stack(&self, languages: &[&str], files: &[&str]) -> bool {
        self.always
            || self
                .languages
                .iter()
                .any(|l| languages.iter().any(|x| x.eq_ignore_ascii_case(l)))
            || self.markers.iter().any(|m| {
                files.iter().any(|f| {
                    let base = f.rsplit('/').next().unwrap_or(f);
                    if m.starts_with('.') { base.ends_with(m.as_str()) } else { base == m }
                })
            })
    }
}

/// The cast of one cake: the members its stack names, then the ones always there.
pub fn cast_for(languages: &[&str], files: &[&str]) -> Vec<&'static Member> {
    let helpers = || cast().iter().filter(|m| !m.head);
    let mut c: Vec<&Member> = helpers()
        .filter(|m| !m.always && m.in_stack(languages, files))
        .collect();
    c.extend(helpers().filter(|m| m.always));
    c
}

/// The head baker of the bakehouse `owner`, shown on its storefront above the rotating cast.
/// The operator names them in `CAKE_HEAD_BAKERS` (`owner=key,owner=key`), so no owner is in
/// cake's own data.
pub fn head_baker(owner: &str) -> Option<&'static Member> {
    head_baker_in(&std::env::var("CAKE_HEAD_BAKERS").unwrap_or_default(), owner)
}

/// The head baker of `owner` in a `owner=key,owner=key` list; only a member marked `head`.
pub fn head_baker_in(list: &str, owner: &str) -> Option<&'static Member> {
    let key = list
        .split(',')
        .filter_map(|pair| pair.split_once('='))
        .find(|(o, _)| o.trim() == owner)?
        .1
        .trim();
    cast().iter().find(|m| m.head && m.key == key)
}

/// The baker of the cake named `seed` (a repository, `owner/name`): one member of its cast, the
/// same one every time for the same name and stack.
pub fn baker(seed: &str, languages: &[&str], files: &[&str]) -> &'static Member {
    let c = cast_for(languages, files);
    c[(hash(seed) % c.len() as u64) as usize]
}

/// The step named `name` (`batter`, `bake`, `ice`, `cut`, `plate`, `serve`).
pub fn step(name: &str) -> Option<&'static Step> {
    steps().iter().find(|s| s.name == name)
}

/// What the member says it is doing: "Ferris is icing lemon-drizzle".
pub fn callout(m: &Member, step: &Step, cake: &str) -> String {
    cast_data()
        .callout
        .replace("{name}", &m.name)
        .replace("{doing}", &step.doing)
        .replace("{cake}", cake)
}

/// One cake maker with its callout under it: the hook a cake's page places. A screen reader
/// hears the drawing told in words (the member's `alt`), then the callout.
pub fn figure(m: &Member, callout: &str) -> String {
    format!(
        "<figure class=\"cake-maker\" data-baker=\"{}\">{}<figcaption><span class=\"vh\">{}. </span>{}</figcaption></figure>",
        esc(&m.key),
        svg(m),
        esc(&m.alt),
        esc(callout)
    )
}

/// The cake verb that does a step, with its other name from cake's own verb table
/// (`cake plate (also cake pin)`), or that nothing does it yet.
fn verb_html(step: &Step) -> String {
    let h = how_data();
    let Some(full) = &step.verb else {
        return esc(&h.not_yet);
    };
    let verb = full.split_whitespace().next().unwrap_or_default();
    let rest = &full[verb.len()..];
    let other = crate::VERB_ALIASES.iter().find_map(|(a, to)| match (*a == verb, *to == verb) {
        (true, _) => Some(*to),
        (_, true) => Some(*a),
        _ => None,
    });
    match other {
        Some(o) => format!(
            "<code>cake {}</code> ({} <code>cake {}{}</code>)",
            esc(full),
            esc(&h.also),
            esc(o),
            esc(rest)
        ),
        None => format!("<code>cake {}</code>", esc(full)),
    }
}

/// How many steps one screen of `/how` holds: three, each drawn big with its sentence.
const STEPS_A_SCREEN: usize = 3;
/// How many cake makers one screen of their credits holds: four small portraits, since a credit
/// carries its licence in full and six of them do not fit a phone's window.
const MAKERS_A_SCREEN: usize = 4;

/// How many screens of `/how` hold the steps; the cake makers come after them.
pub fn how_step_screens() -> usize {
    steps().len().div_ceil(STEPS_A_SCREEN)
}

/// How many screens `/how` has: the steps, then who the cake makers are.
pub fn how_screens() -> usize {
    how_step_screens() + cast().len().div_ceil(MAKERS_A_SCREEN)
}

/// Screen `n` (from 1) of `/how`, or `None` past the last. First the steps in order, three a
/// screen, each acted out by the next member of the whole cast, with its number, its one sentence
/// and the cake verb that does it; then who every cake maker is and whose they are, four a screen,
/// each drawn.
pub fn how_html(n: usize) -> Option<String> {
    let h = how_data();
    let all = cast();
    let first = n.checked_sub(1)?.saturating_mul(STEPS_A_SCREEN);
    if n <= how_step_screens() {
        let mut b = format!("<ol class=\"how-steps\" start=\"{}\">", first + 1);
        for (i, s) in h.step.iter().enumerate().skip(first).take(STEPS_A_SCREEN) {
            let m = &all[i % all.len()];
            b += &format!(
                "<li><div class=\"how-words\"><h2><span class=\"how-n\">{}</span> {}</h2><p>{}</p><p class=\"how-verb\">{}</p></div>{}</li>",
                i + 1,
                esc(&s.name),
                esc(&s.says),
                verb_html(s),
                figure(m, &callout(m, s, &h.cake))
            );
        }
        return Some(b + "</ol>");
    }
    let first = (n - how_step_screens() - 1).saturating_mul(MAKERS_A_SCREEN);
    if first >= all.len() {
        return None;
    }
    let mut b = format!("<h2>{}</h2><ul class=\"credits\">", esc(&h.credits));
    for m in all.iter().skip(first).take(MAKERS_A_SCREEN) {
        let line = h
            .credit
            .replace("{name}", &m.name)
            .replace("{nod}", &m.nod)
            .replace("{licence}", &m.licence);
        b += &format!(
            "<li>{}<p><span class=\"vh\">{}. </span>{}</p></li>",
            svg(m),
            esc(&m.alt),
            esc(&line)
        );
    }
    Some(b + "</ul>")
}

const INK: &str = "var(--on-layer)";
const CREAM: &str = "var(--cream)";
const CHEEK: &str = "var(--m-cheek)";
const SPARKLE: &str = "var(--m-sparkle)";

/// Two eyes with a shine and a smile, centred on `x`, eyes at height `y`.
fn face(x: f64, y: f64, gap: f64) -> String {
    let (l, r) = (x - gap, x + gap);
    format!(
        "<circle cx=\"{l}\" cy=\"{y}\" r=\"2.6\" fill=\"{INK}\"/><circle cx=\"{r}\" cy=\"{y}\" r=\"2.6\" fill=\"{INK}\"/>\
<circle cx=\"{}\" cy=\"{}\" r=\"0.9\" fill=\"var(--cream)\"/><circle cx=\"{}\" cy=\"{}\" r=\"0.9\" fill=\"var(--cream)\"/>\
<circle cx=\"{}\" cy=\"{}\" r=\"2.2\" fill=\"{CHEEK}\" opacity=\"0.85\"/><circle cx=\"{}\" cy=\"{}\" r=\"2.2\" fill=\"{CHEEK}\" opacity=\"0.85\"/>\
<path d=\"M{} {} Q{x} {} {} {}\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"1.8\" stroke-linecap=\"round\"/>",
        l + 0.9,
        y - 0.9,
        r + 0.9,
        y - 0.9,
        l - 2.8,
        y + 4.0,
        r + 2.8,
        y + 4.0,
        x - 3.5,
        y + 4.5,
        y + 8.0,
        x + 3.5,
        y + 4.5
    )
}

/// Two eyes with a shine, centred on `x`, at height `y`, of radius `r`.
fn eyes(x: f64, y: f64, gap: f64, r: f64) -> String {
    let (l, rr) = (x - gap, x + gap);
    let s = r * 0.35;
    format!(
        "<circle cx=\"{l}\" cy=\"{y}\" r=\"{r}\" fill=\"{INK}\"/><circle cx=\"{rr}\" cy=\"{y}\" r=\"{r}\" fill=\"{INK}\"/>\
<circle cx=\"{}\" cy=\"{}\" r=\"{s}\" fill=\"var(--cream)\"/><circle cx=\"{}\" cy=\"{}\" r=\"{s}\" fill=\"var(--cream)\"/>",
        l + s,
        y - s,
        rr + s,
        y - s
    )
}

/// A whisk held at (`x`, `y`): a handle and three loops.
fn whisk(x: f64, y: f64) -> String {
    format!(
        "<g transform=\"translate({x} {y}) rotate(-25)\"><path d=\"M0 0 L0 8\" stroke=\"{INK}\" stroke-width=\"2.4\" stroke-linecap=\"round\"/>\
<path d=\"M0 0 Q-5 -8 0 -13 Q5 -8 0 0 M0 0 Q-2.5 -8 0 -13 Q2.5 -8 0 0\" fill=\"none\" stroke=\"var(--m-steam)\" stroke-width=\"1.4\"/></g>"
    )
}

/// The baker's hat, its band's bottom at `y`, with a sparkle on the puff.
fn hat(y: f64) -> String {
    hat_sized(y, 1.0)
}

/// The baker's hat at `s` times its size, still centred, its band's bottom at `y`.
fn hat_sized(y: f64, s: f64) -> String {
    format!(
        "<g class=\"cm-hat\" transform=\"translate(32 {y}) scale({s}) translate(-32 -26)\"><path d=\"M18 22 Q10 20 12 13 Q14 6 22 8 Q26 1 33 3.5 Q41 1 44 8 Q53 7 52 15 Q52 21 46 22 Z\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>\
<rect x=\"18\" y=\"20\" width=\"28\" height=\"6\" rx=\"2\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<path d=\"M40 7 L41.2 10.3 L44.5 11.5 L41.2 12.7 L40 16 L38.8 12.7 L35.5 11.5 L38.8 10.3 Z\" fill=\"{SPARKLE}\"/></g>"
    )
}

/// The member's own body (below its hat), drawn on a 64 by 64 square, and its hat: the members
/// whose hat is not the usual one draw it here.
fn dressed(key: &str) -> String {
    match key {
        "bobbit" => {
            // long soft ears with glowing antenna tips, the tiny hat between them
            let c = "var(--m-lilac)";
            format!(
                "<ellipse cx=\"22\" cy=\"20\" rx=\"5.5\" ry=\"13\" fill=\"{c}\" stroke=\"{INK}\" stroke-width=\"2\" transform=\"rotate(-12 22 20)\"/>\
<ellipse cx=\"42\" cy=\"20\" rx=\"5.5\" ry=\"13\" fill=\"{c}\" stroke=\"{INK}\" stroke-width=\"2\" transform=\"rotate(12 42 20)\"/>\
<ellipse cx=\"22\" cy=\"21\" rx=\"2.6\" ry=\"9\" fill=\"var(--m-rose)\" transform=\"rotate(-12 22 21)\"/><ellipse cx=\"42\" cy=\"21\" rx=\"2.6\" ry=\"9\" fill=\"var(--m-rose)\" transform=\"rotate(12 42 21)\"/>\
<path d=\"M19 8 L17 3 M45 8 L47 3\" stroke=\"{INK}\" stroke-width=\"1.6\" stroke-linecap=\"round\"/>\
<circle cx=\"16.6\" cy=\"2.8\" r=\"2.4\" fill=\"var(--m-mint)\" stroke=\"{INK}\" stroke-width=\"1.2\"/><circle cx=\"47.4\" cy=\"2.8\" r=\"2.4\" fill=\"var(--m-mint)\" stroke=\"{INK}\" stroke-width=\"1.2\"/>\
<ellipse cx=\"32\" cy=\"46\" rx=\"15\" ry=\"13\" fill=\"{c}\" stroke=\"{INK}\" stroke-width=\"2\"/>{}\
<circle cx=\"23\" cy=\"50\" r=\"2.4\" fill=\"{CHEEK}\" opacity=\"0.85\"/><circle cx=\"41\" cy=\"50\" r=\"2.4\" fill=\"{CHEEK}\" opacity=\"0.85\"/>\
<path d=\"M30 51 Q32 53 34 51\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"1.6\" stroke-linecap=\"round\"/>{}{}",
                eyes(32.0, 44.0, 6.0, 3.8),
                whisk(51.0, 52.0),
                hat_sized(34.5, 0.42)
            )
        }
        // ClaxBot is tall: a smaller hat keeps it inside the square
        "claxbot" => {
            let (b, band) = body("claxbot");
            b + &hat_sized(band + 2.0, 0.75)
        }
        k => {
            let (b, band) = body(k);
            b + &hat(band)
        }
    }
}

fn body(key: &str) -> (String, f64) {
    match key {
        "jay" => {
            let c = "var(--m-blueberry)";
            (
                format!(
                    "<path d=\"M19 34 Q10 30 12 22 Q18 28 22 30 Z\" fill=\"{c}\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>\
<ellipse cx=\"17\" cy=\"48\" rx=\"5\" ry=\"8\" fill=\"var(--m-blueberry-deep)\" stroke=\"{INK}\" stroke-width=\"2\"/><ellipse cx=\"47\" cy=\"48\" rx=\"5\" ry=\"8\" fill=\"var(--m-blueberry-deep)\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<circle cx=\"32\" cy=\"43\" r=\"15\" fill=\"{c}\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<ellipse cx=\"32\" cy=\"49\" rx=\"10\" ry=\"8\" fill=\"var(--cream)\"/>{}\
<path d=\"M29 46 L35 46 L32 50.5 Z\" fill=\"var(--m-apricot)\" stroke=\"{INK}\" stroke-width=\"1.4\" stroke-linejoin=\"round\"/>\
<circle cx=\"24\" cy=\"48\" r=\"2.2\" fill=\"{CHEEK}\" opacity=\"0.85\"/><circle cx=\"40\" cy=\"48\" r=\"2.2\" fill=\"{CHEEK}\" opacity=\"0.85\"/>",
                    eyes(32.0, 40.0, 5.5, 2.8)
                ),
                30.0,
            )
        }
        "forky" => {
            let c = "var(--m-grape)";
            (
                format!(
                    "<path d=\"M21 44 Q13 42 11 36 M43 44 Q51 42 52 34\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"2.4\" stroke-linecap=\"round\"/>\
<circle cx=\"11\" cy=\"35\" r=\"3\" fill=\"{c}\" stroke=\"{INK}\" stroke-width=\"1.6\"/>{}\
<circle cx=\"32\" cy=\"45\" r=\"13\" fill=\"{c}\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<path d=\"M28 52 L28 57 M36 52 Q36 55 28 57\" fill=\"none\" stroke=\"var(--cream)\" stroke-width=\"2\" stroke-linecap=\"round\"/>\
<circle cx=\"28\" cy=\"52\" r=\"1.5\" fill=\"var(--cream)\"/><circle cx=\"36\" cy=\"52\" r=\"1.5\" fill=\"var(--cream)\"/>\
<path d=\"M27 61 L27 58 M37 61 L37 58\" stroke=\"{INK}\" stroke-width=\"2.4\" stroke-linecap=\"round\"/>{}",
                    whisk(52.0, 36.0),
                    face(32.0, 42.0, 5.0)
                ),
                33.0,
            )
        }
        "crate" => (
            format!(
                "<rect x=\"15\" y=\"30\" width=\"34\" height=\"30\" rx=\"4\" fill=\"var(--m-biscuit)\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<path d=\"M15 52 L49 52 M15 38 L49 38\" stroke=\"var(--m-toast)\" stroke-width=\"1.6\"/>\
<path d=\"M19 33 L19 57 M45 33 L45 57\" stroke=\"var(--m-toast)\" stroke-width=\"1.6\"/>{}",
                face(32.0, 43.0, 6.0)
            ),
            31.0,
        ),
        "hop" => (
            // a bunny (the other kind of bun): short floppy ears out to the sides, a round tail
            format!(
                "<ellipse cx=\"14\" cy=\"34\" rx=\"4.5\" ry=\"10\" fill=\"var(--m-milk)\" stroke=\"{INK}\" stroke-width=\"2\" transform=\"rotate(-50 14 34)\"/>\
<ellipse cx=\"50\" cy=\"34\" rx=\"4.5\" ry=\"10\" fill=\"var(--m-milk)\" stroke=\"{INK}\" stroke-width=\"2\" transform=\"rotate(50 50 34)\"/>\
<circle cx=\"49\" cy=\"56\" r=\"4\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.6\"/>\
<ellipse cx=\"32\" cy=\"45\" rx=\"16\" ry=\"14\" fill=\"var(--m-milk)\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<path d=\"M30.5 46 L33.5 46 L32 48 Z\" fill=\"var(--m-nose)\"/>\
<path d=\"M30 52 L30 54.5 L34 54.5 L34 52\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.2\"/>\
<circle cx=\"25\" cy=\"43\" r=\"2.6\" fill=\"{INK}\"/><circle cx=\"39\" cy=\"43\" r=\"2.6\" fill=\"{INK}\"/>\
<circle cx=\"25.9\" cy=\"42.1\" r=\"0.9\" fill=\"var(--cream)\"/><circle cx=\"39.9\" cy=\"42.1\" r=\"0.9\" fill=\"var(--cream)\"/>\
<circle cx=\"21.5\" cy=\"48\" r=\"2.2\" fill=\"{CHEEK}\" opacity=\"0.85\"/><circle cx=\"42.5\" cy=\"48\" r=\"2.2\" fill=\"{CHEEK}\" opacity=\"0.85\"/>"
            ),
            32.5,
        ),
        "lens" => (
            format!(
                "<path d=\"M40 50 L52 62\" stroke=\"var(--m-teal)\" stroke-width=\"6\" stroke-linecap=\"round\"/>\
<path d=\"M40 50 L52 62\" stroke=\"{INK}\" stroke-width=\"1.4\" stroke-linecap=\"round\" opacity=\"0.4\"/>\
<circle cx=\"31\" cy=\"41\" r=\"14\" fill=\"var(--m-frost)\" stroke=\"var(--m-teal)\" stroke-width=\"4.5\"/>\
<circle cx=\"31\" cy=\"41\" r=\"16.2\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"1.4\"/>\
<path d=\"M22 34 Q24 30 28 29\" fill=\"none\" stroke=\"var(--cream)\" stroke-width=\"2\" stroke-linecap=\"round\"/>{}",
                face(31.0, 40.0, 5.0)
            ),
            27.5,
        ),
        "claxbot" => (
            // a tall neon robot with a shield on its chest, holding a whisk
            format!(
                "<g transform=\"translate(4 4.5) scale(0.35)\" stroke=\"{INK}\" stroke-width=\"5\" stroke-linejoin=\"round\">\
<path d=\"M50,104 q-22,6 -24,30 M110,104 q22,6 24,30\" fill=\"none\" stroke-linecap=\"round\"/>\
<rect x=\"44\" y=\"34\" width=\"72\" height=\"52\" rx=\"14\" fill=\"var(--m-ice)\"/>\
<rect x=\"50\" y=\"92\" width=\"60\" height=\"62\" rx=\"12\" fill=\"var(--m-ice)\"/>\
<rect x=\"56\" y=\"156\" width=\"18\" height=\"24\" rx=\"6\" fill=\"var(--m-ice)\"/><rect x=\"86\" y=\"156\" width=\"18\" height=\"24\" rx=\"6\" fill=\"var(--m-ice)\"/>\
<path d=\"M80,100 l18,7 v14 q0,16 -18,24 q-18,-8 -18,-24 v-14 z\" fill=\"var(--m-lemon)\"/>\
<circle cx=\"66\" cy=\"56\" r=\"7\" fill=\"var(--m-lemon)\"/><circle cx=\"94\" cy=\"56\" r=\"7\" fill=\"var(--m-lemon)\"/>\
<path d=\"M68,72 q12,8 24,0\" fill=\"none\" stroke-linecap=\"round\"/></g>\
<circle cx=\"25.5\" cy=\"27\" r=\"2\" fill=\"{CHEEK}\" opacity=\"0.85\"/><circle cx=\"38.5\" cy=\"27\" r=\"2\" fill=\"{CHEEK}\" opacity=\"0.85\"/>{}",
                whisk(51.0, 52.0)
            ),
            17.5,
        ),
        "boxie" => (
            // a friendly box whose edges hold a little cake inside
            format!(
                "<rect x=\"13\" y=\"27\" width=\"38\" height=\"34\" rx=\"7\" fill=\"var(--m-blush)\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<rect x=\"17\" y=\"31\" width=\"30\" height=\"26\" rx=\"4\" fill=\"none\" stroke=\"var(--m-bubblegum)\" stroke-width=\"1.4\" stroke-dasharray=\"2.5 2\"/>\
<rect x=\"24\" y=\"47\" width=\"16\" height=\"8\" rx=\"1.5\" fill=\"var(--m-butter)\" stroke=\"{INK}\" stroke-width=\"1.4\"/>\
<path d=\"M24 49 Q28 51 32 49 Q36 51 40 49\" fill=\"none\" stroke=\"var(--cream)\" stroke-width=\"1.6\"/>\
<circle cx=\"32\" cy=\"45\" r=\"1.6\" fill=\"var(--m-sparkle)\"/>\
<path d=\"M13 44 Q6 42 7 36 M51 44 Q58 42 57 36\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"2.2\" stroke-linecap=\"round\"/>{}",
                face(32.0, 37.0, 6.0).replace("r=\"2.6\"", "r=\"2.3\"")
            ),
            28.0,
        ),
        "ferris" => {
            let c = "var(--m-tangerine)";
            let legs: String = [-1.0f64, 1.0]
                .iter()
                .flat_map(|s| {
                    (0..3).map(move |i| {
                        let x0 = 32.0 + s * 12.0;
                        let x1 = 32.0 + s * (20.0 + 2.0 * i as f64);
                        let y1 = 54.0 + 3.0 * i as f64;
                        format!(
                            "<path d=\"M{x0} {} L{x1} {y1}\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linecap=\"round\"/>",
                            48.0 + 2.0 * i as f64
                        )
                    })
                })
                .collect();
            (
                format!(
                    "{legs}<path d=\"M18 40 L9 30 M46 40 L55 30\" stroke=\"{INK}\" stroke-width=\"2.2\" stroke-linecap=\"round\"/>\
<path d=\"M9 31 m-5 0 a5 5 0 1 0 10 0 l-5 -1 z\" fill=\"{c}\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>\
<path d=\"M55 31 m-5 0 a5 5 0 1 0 10 0 l-5 -1 z\" fill=\"{c}\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>\
<path d=\"M14 46 Q14 32 32 32 Q50 32 50 46 Q50 54 32 54 Q14 54 14 46 Z\" fill=\"{c}\" stroke=\"{INK}\" stroke-width=\"2\"/>{}",
                    face(32.0, 41.0, 6.0)
                ),
                33.0,
            )
        }
        "flake" => {
            let c = "var(--m-sky)";
            let arms: String = (0..6)
                .map(|i| {
                    let a = std::f64::consts::PI / 3.0 * i as f64 + std::f64::consts::PI / 6.0;
                    let (x, y) = (32.0 + 20.0 * a.cos(), 44.0 + 17.0 * a.sin());
                    let (mx, my) = (32.0 + 14.0 * a.cos(), 44.0 + 12.0 * a.sin());
                    let (px, py) = (-a.sin() * 4.0, a.cos() * 4.0);
                    format!(
                        "<path d=\"M32 44 L{x:.1} {y:.1} M{:.1} {:.1} L{mx:.1} {my:.1} L{:.1} {:.1}\" stroke=\"{c}\" stroke-width=\"4.5\" stroke-linecap=\"round\" stroke-linejoin=\"round\" fill=\"none\"/>",
                        mx + (x - mx) * 0.6 + px,
                        my + (y - my) * 0.6 + py,
                        mx + (x - mx) * 0.6 - px,
                        my + (y - my) * 0.6 - py
                    )
                })
                .collect();
            (
                format!(
                    "{arms}<circle cx=\"32\" cy=\"44\" r=\"11\" fill=\"var(--m-cloud)\" stroke=\"{INK}\" stroke-width=\"2\"/>{}",
                    face(32.0, 42.0, 4.5)
                ),
                34.5,
            )
        }
        "sprout" => (
            format!(
                "<path d=\"M22 52 L42 52 L39 62 L25 62 Z\" fill=\"var(--m-petal)\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>\
<path d=\"M32 52 L32 46\" stroke=\"var(--m-stem)\" stroke-width=\"3\"/>\
<path d=\"M30 48 Q16 50 12 40 Q24 36 30 46 Z\" fill=\"var(--m-leaf)\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>\
<path d=\"M34 48 Q48 50 52 40 Q40 36 34 46 Z\" fill=\"var(--m-leaf)\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>\
<circle cx=\"32\" cy=\"36\" r=\"10\" fill=\"var(--m-pistachio)\" stroke=\"{INK}\" stroke-width=\"2\"/>{}",
                face(32.0, 35.0, 4.0)
            ),
            28.0,
        ),
        "ellie" => {
            let c = "var(--m-violet)";
            (
                format!(
                    "<ellipse cx=\"15\" cy=\"42\" rx=\"9\" ry=\"12\" fill=\"var(--m-lavender)\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<ellipse cx=\"49\" cy=\"42\" rx=\"9\" ry=\"12\" fill=\"var(--m-lavender)\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<circle cx=\"32\" cy=\"41\" r=\"14\" fill=\"{c}\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<path d=\"M29 49 Q28 58 33 60 Q38 61 38 56\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"7\" stroke-linecap=\"round\"/>\
<path d=\"M29 49 Q28 58 33 60 Q38 61 38 56\" fill=\"none\" stroke=\"{c}\" stroke-width=\"3.5\" stroke-linecap=\"round\"/>{}",
                    face(32.0, 39.0, 5.5)
                ),
                29.0,
            )
        }
        "gopher" => (
            format!(
                "<circle cx=\"20\" cy=\"30\" r=\"4\" fill=\"var(--m-seafoam)\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<circle cx=\"44\" cy=\"30\" r=\"4\" fill=\"var(--m-seafoam)\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<rect x=\"17\" y=\"27\" width=\"30\" height=\"34\" rx=\"15\" fill=\"var(--m-seafoam)\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<circle cx=\"26\" cy=\"38\" r=\"5.5\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.6\"/><circle cx=\"38\" cy=\"38\" r=\"5.5\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.6\"/>\
<circle cx=\"27\" cy=\"38.5\" r=\"2.4\" fill=\"{INK}\"/><circle cx=\"39\" cy=\"38.5\" r=\"2.4\" fill=\"{INK}\"/>\
<ellipse cx=\"32\" cy=\"45\" rx=\"3\" ry=\"2\" fill=\"var(--m-nose)\"/>\
<rect x=\"30\" y=\"47\" width=\"4\" height=\"4\" rx=\"0.8\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.2\"/>\
<circle cx=\"21\" cy=\"46\" r=\"2.2\" fill=\"{CHEEK}\" opacity=\"0.85\"/><circle cx=\"43\" cy=\"46\" r=\"2.2\" fill=\"{CHEEK}\" opacity=\"0.85\"/>"
            ),
            30.0,
        ),
        "twig" => {
            let c = "var(--m-bubblegum)";
            (
                format!(
                    "<path d=\"M32 62 L32 44 M32 56 Q32 50 46 46\" fill=\"none\" stroke=\"{c}\" stroke-width=\"5\" stroke-linecap=\"round\"/>\
<circle cx=\"47\" cy=\"46\" r=\"4.5\" fill=\"{c}\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<circle cx=\"32\" cy=\"58\" r=\"3.5\" fill=\"var(--m-candy)\" stroke=\"{INK}\" stroke-width=\"2\"/>\
<circle cx=\"32\" cy=\"36\" r=\"11\" fill=\"var(--m-candy)\" stroke=\"{INK}\" stroke-width=\"2\"/>{}",
                    face(32.0, 35.0, 4.5)
                ),
                28.0,
            )
        }
        cat => {
            let (fur, extra) = if cat == "biscuit" {
                (
                    "var(--m-caramel)",
                    format!(
                        "<path d=\"M28 29 L29 33 M32 28 L32 33 M36 29 L35 33\" stroke=\"{INK}\" stroke-width=\"1.8\" stroke-linecap=\"round\"/>"
                    ),
                )
            } else {
                ("var(--m-vanilla)", String::new())
            };
            (
                format!(
                    "<path d=\"M18 34 L17 20 L28 28 Z M46 34 L47 20 L36 28 Z\" fill=\"{fur}\" stroke=\"{INK}\" stroke-width=\"2\" stroke-linejoin=\"round\"/>\
<path d=\"M19.5 30 L19 23.5 L24.5 27.5 Z M44.5 30 L45 23.5 L39.5 27.5 Z\" fill=\"var(--m-petal)\"/>\
<ellipse cx=\"32\" cy=\"42\" rx=\"16\" ry=\"14\" fill=\"{fur}\" stroke=\"{INK}\" stroke-width=\"2\"/>{extra}\
<path d=\"M30.5 44 L33.5 44 L32 46 Z\" fill=\"var(--m-nose)\"/>\
<path d=\"M14 44 L23 45 M14 48 L23 47 M50 44 L41 45 M50 48 L41 47\" stroke=\"{INK}\" stroke-width=\"1.2\" stroke-linecap=\"round\"/>{}",
                    face(32.0, 40.0, 6.0)
                ),
                31.0,
            )
        }
    }
}

/// The member's drawing. Like every drawing in the shop it is hidden from a screen reader, which
/// hears the member's `alt` in words beside it instead (see [`figure`]).
pub fn svg(m: &Member) -> String {
    let b = dressed(&m.key);
    format!(
        "<svg class=\"cake-maker-art\" viewBox=\"0 0 64 64\" aria-hidden=\"true\" focusable=\"false\">\
<style>@media (prefers-reduced-motion: no-preference) {{ .cm-hat {{ transform-box: fill-box; transform-origin: 50% 100%; animation: cm-wiggle 2.6s ease-in-out infinite; }} }} @keyframes cm-wiggle {{ 0%, 100% {{ rotate: 0deg; }} 50% {{ rotate: -7deg; }} }}</style>\
{b}</svg>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_member_is_whole() {
        let mut keys = std::collections::HashSet::new();
        for m in cast() {
            assert!(keys.insert(m.key.as_str()), "{} twice", m.key);
            assert!(!m.name.is_empty() && !m.licence.is_empty(), "{}", m.key);
            assert!(m.alt.starts_with(&m.name), "{}: alt names the member", m.key);
            assert!(m.alt.contains("baker's hat"), "{}: alt says the hat", m.key);
            assert!(
                m.always || m.head || !m.languages.is_empty() || !m.markers.is_empty(),
                "{}: something brings it into a cast",
                m.key
            );
        }
        for k in [
            "ferris", "flake", "sprout", "ellie", "gopher", "jay", "forky", "crate", "hop", "lens",
            "twig", "mochi", "biscuit", "claxbot", "bobbit", "boxie",
        ] {
            assert!(keys.contains(k), "{k} is in the cast");
        }
    }

    #[test]
    fn every_drawing_takes_its_colours_from_the_tokens() {
        // no literal colour in a drawing: each fill and stroke names a token of design/tokens.json
        // (the cake makers' palette, color.mascot, or the shared on-layer and cream)
        let tokens = include_str!("../../../design/tokens.css");
        for m in cast() {
            let s = svg(m);
            assert!(!s.contains('#'), "{}: a literal colour in its drawing", m.key);
            for (i, _) in s.match_indices("var(--") {
                let name: String =
                    s[i + 4..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
                assert!(tokens.contains(&format!("{name}:")), "{}: {name} is not a token", m.key);
            }
        }
    }

    #[test]
    fn each_bakehouse_has_its_head_baker() {
        let list = "sugarplum=claxbot, crumbworks = bobbit,boxbakery=boxie,oops=ferris";
        assert_eq!(head_baker_in(list, "sugarplum").unwrap().name, "ClaxBot");
        assert_eq!(head_baker_in(list, "crumbworks").unwrap().name, "Bobbit");
        assert_eq!(head_baker_in(list, "boxbakery").unwrap().name, "Boxie");
        assert!(head_baker_in(list, "someone-else").is_none());
        assert!(head_baker_in(list, "oops").is_none(), "only a head baker heads a bakehouse");
        assert!(head_baker_in("", "sugarplum").is_none());
        // a head baker is never a stack helper
        let all = cast_for(&["Rust", "Go", "SQL", "Nix"], &[".jj", ".github", "Cargo.lock", "bun.lock", ".semgrep.yml", "grammar.js"]);
        assert!(all.iter().all(|m| !m.head));
        assert_eq!(all.len(), cast().len() - 3);
    }

    #[test]
    fn the_cast_comes_from_the_stack() {
        let keys = |c: Vec<&'static Member>| c.into_iter().map(|m| m.key.as_str()).collect::<Vec<&'static str>>();
        assert_eq!(
            keys(cast_for(&["Rust"], &["flake.nix", "crates/x/src/main.rs"])),
            ["ferris", "flake", "twig", "mochi", "biscuit"]
        );
        assert_eq!(keys(cast_for(&["go"], &[])), ["gopher", "twig", "mochi", "biscuit"]);
        assert_eq!(keys(cast_for(&[], &[])), ["twig", "mochi", "biscuit"]);
        // a marker is a whole file name, or an ending when it starts with a dot
        assert_eq!(keys(cast_for(&[], &["notflake.nixx"])), ["twig", "mochi", "biscuit"]);
    }

    #[test]
    fn one_cake_keeps_one_baker() {
        let stack = (["Rust"], ["flake.nix", "grammar.js", "x.sql", "go.mod"]);
        let a = baker("crumbworks/lemon-drizzle", &stack.0, &stack.1);
        for _ in 0..3 {
            assert_eq!(baker("crumbworks/lemon-drizzle", &stack.0, &stack.1).key, a.key);
        }
        // different cakes reach different bakers
        let seen: std::collections::HashSet<&str> = (0..40)
            .map(|i| baker(&format!("o/cake-{i}"), &stack.0, &stack.1).key.as_str())
            .collect();
        assert!(seen.len() >= 5, "{seen:?}");
    }

    #[test]
    fn a_callout_reads_from_data() {
        let ferris = cast().iter().find(|m| m.key == "ferris").unwrap();
        assert_eq!(callout(ferris, step("ice").unwrap(), "lemon-drizzle"), "Ferris is icing lemon-drizzle");
        let f = figure(ferris, "Ferris is icing lemon-drizzle");
        // the drawing is hidden from a screen reader, which hears it told in words, then the callout
        assert!(f.contains(&format!(
            "<figcaption><span class=\"vh\">{}. </span>Ferris is icing lemon-drizzle</figcaption>",
            esc(&ferris.alt)
        )));
        assert!(f.contains("<svg class=\"cake-maker-art\" viewBox=\"0 0 64 64\" aria-hidden=\"true\""));
        assert!(!f.contains("role=\"img\""));
    }

    #[test]
    fn the_hat_moves_only_without_reduced_motion() {
        for m in cast() {
            let s = svg(m);
            let style = &s[s.find("<style>").unwrap()..s.find("</style>").unwrap()];
            let guarded = style.find("prefers-reduced-motion: no-preference").unwrap();
            assert_eq!(style.find("animation"), style[guarded..].find("animation").map(|i| i + guarded));
            assert!(s.contains("class=\"cm-hat\""), "{} wears the hat", m.key);
        }
    }

    /// `CAKE_CAST_GALLERY=<file>` writes every member with a callout to one page, for a look.
    #[test]
    fn gallery() {
        let Some(out) = std::env::var_os("CAKE_CAST_GALLERY") else { return };
        // the drawings name their colours as tokens, so the page carries tokens.css
        let mut b = format!(
            "<!doctype html><meta charset=utf-8><style>{}body{{font:var(--text-m) var(--body);background:var(--cream);display:flex;flex-wrap:wrap;gap:var(--gap);padding:var(--gap)}}figure{{margin:0;width:calc(var(--cake)*1.5);text-align:center}}svg{{width:calc(var(--cake)*1.3);height:auto}}</style>",
            include_str!("../../../design/tokens.css")
        );
        for (i, m) in cast().iter().enumerate() {
            let s = &steps()[i % steps().len()];
            b += &figure(m, &callout(m, s, "lemon-drizzle"));
        }
        std::fs::write(out, b).unwrap();
    }

    #[test]
    fn how_is_the_real_flow() {
        let names: Vec<&str> = steps().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["batter", "bake", "ice", "cut", "plate", "serve"]);
        for s in steps() {
            let Some(v) = &s.verb else {
                assert_eq!(s.name, "bake", "only the batter bake is not built yet");
                continue;
            };
            let verb = v.split_whitespace().next().unwrap();
            assert!(
                crate::USAGE.contains(&format!("\n  {verb} "))
                    || crate::VERB_ALIASES.iter().any(|(a, _)| *a == verb),
                "{}: cake {verb} is a verb",
                s.name
            );
            if let Some(flag) = v.split_whitespace().nth(1) {
                assert!(crate::USAGE.contains(&format!("\n  {verb} [{flag}")), "cake {v} is in the usage");
            }
        }
        // three a screen: the six steps on two, then the cake makers, and nothing past the last
        assert_eq!(how_step_screens(), 2);
        assert_eq!(how_screens(), 2 + cast().len().div_ceil(4));
        assert!(how_html(0).is_none() && how_html(how_screens() + 1).is_none());
        let screens: Vec<String> = (1..=how_screens()).map(|n| how_html(n).unwrap()).collect();
        let h = screens.concat();
        for s in &screens[..2] {
            assert_eq!(s.matches("</div><figure class=\"cake-maker\"").count(), 3, "{s}");
        }
        // the list keeps counting on its second screen
        assert!(screens[1].starts_with("<ol class=\"how-steps\" start=\"4\">"), "{}", screens[1]);
        assert!(h.contains("<h2><span class=\"how-n\">4</span> cut</h2>"), "{h}");
        assert_eq!(h.matches("<li>").count(), 6 + cast().len(), "six steps, then one credit each");
        assert!(!h.contains("<a "), "no links: the page names no host");
        assert!(h.contains("is icing your cake"));
        assert!(h.contains("<p class=\"how-verb\"><code>cake bake --apply</code></p>"));
        assert!(h.contains("<p class=\"how-verb\">No cake verb does this yet: the batter bake is not built.</p>"));
        assert!(h.contains("<code>cake plate</code> (also <code>cake pin</code>)"));
        assert!(h.contains("<p class=\"how-verb\"><code>cake ice</code></p>"));
        assert_eq!(h.matches("<ul class=\"credits\">").count(), cast().len().div_ceil(4));
        assert!(h.contains("Ferris, for Rust: Ferris is CC0"));
        // every drawing is hidden from a screen reader, and every cake maker is told in words
        assert_eq!(h.matches("<svg ").count(), h.matches("aria-hidden=\"true\"").count(), "{h}");
        for m in cast() {
            assert!(h.contains(&format!("<span class=\"vh\">{}. </span>", esc(&m.alt))), "{}", m.key);
        }
    }
}
