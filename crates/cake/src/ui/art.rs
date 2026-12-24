//! The drawings of the cake shop pages: cakes, slices, bakers, arrows and the sprinkles behind
//! everything. A cake is built from a hash of its name, the way a game builds a character, layer by
//! layer: plate, feet, tiers, sponges, pattern, filling, frosting, drip, piping, sprinkles, topper,
//! gloves, what it wears and what it holds. Nobody picks, and nothing is drawn for one project.
//! Each layer is one roll of its own stream ([`roll`]: recipe, layer, name), so a part added to one
//! list leaves the other layers alone. The same name always gives the same cake, until [`RECIPE`]
//! changes.
//!
//! The geometry of each part is drawn here, to shared anchors, so any two parts fit. Its colour and
//! its motion are the stylesheet's: the svg carries `data-sponge`, `data-frosting` and so on, every
//! layer is a `<g class="l-…" data-part="…">`, and `ui.css` sets `--c-…` from them. No drawing has
//! an id, so any number share a page.
//!
//! A cake is really sliced. Every served slice is a piece gone from the top tier: the cut goes
//! through the cake, and the two cut faces show the rainbow layers of the cake mark. The slices
//! still in the cake are scored on the icing with dashed lines. So a cake nobody has cut is
//! whole, a cake with a plan is scored, and a cake being served is open.
//!
//! Every cake, slice and baker is a character: a face, and on a cake two arms and two shoes. The
//! face says what the slices say. A cake with no slices is asleep, a planned one is wide awake with
//! its arms up, one being served winks and waves, and one all served beams.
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
const PLATE: &str = "var(--plate)";
const DRIP: &str = "var(--c-drip)";
/// A cake's own colours: custom properties `ui.css` sets from the svg's data attributes.
const SPONGE: [&str; 3] = ["var(--c-sponge)", "var(--c-sponge-2)", "var(--c-sponge-3)"];
const ICING: &str = "var(--c-frosting)";
const FILLING: &str = "var(--c-filling)";
const GLOVE: &str = "var(--c-gloves)";
/// The bright colours a cake rolls: what sits on top and the bow, what it holds, and its shoes.
const TRIM: &str = "var(--c-trim)";
const HOLD: &str = "var(--c-hold)";
const SHOES: &str = "var(--c-shoes)";
const SPRINKLE: [&str; 5] = [
    "var(--sprinkle-berry)",
    "var(--sprinkle-mint)",
    "var(--sprinkle-sky)",
    "var(--sprinkle-gold)",
    "var(--sprinkle-grape)",
];
/// The layers inside every cake, top to bottom: the cake mark's own rainbow, in sponge.
const RAINBOW: [&str; 6] = [
    "var(--sponge-berry)",
    "var(--sponge-honey)",
    "var(--sponge-lemon)",
    "var(--sponge-mint)",
    "var(--sponge-sky)",
    "var(--sponge-grape)",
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

/// The version of the recipe. It is part of every hash, so a later recipe can be told from this
/// one, and it is written on every drawing (`data-recipe`). Change it only to reshuffle every cake
/// on purpose: a part added to one layer's list moves that layer, for some cakes, and no other.
pub const RECIPE: &str = "cake-v1";

/// One roll of one layer's own stream: which of `n` parts the layer `layer` of `name`'s cake gets.
/// Each layer hashes its own name with the cake's, so no two layers share bits.
fn roll(name: &str, layer: &str, n: usize) -> usize {
    (hash(&format!("{RECIPE}/{layer}/{name}")) % n as u64) as usize
}

/// [`roll`], stepped on past the parts `bad` refuses (the ones that clash with a layer already
/// chosen). The roll itself never depends on another layer: only a clash moves it.
fn roll_but(name: &str, layer: &str, list: &'static [&'static str], bad: impl Fn(&str) -> bool) -> &'static str {
    let r = roll(name, layer, list.len());
    let ok = (0..list.len()).map(|k| list[(r + k) % list.len()]).find(|p| !bad(p));
    ok.unwrap_or(list[r])
}

/// The parts of each layer, bottom of the cake to top. Adding a part is adding a word here and a
/// shape (or, for a colour, a rule in `ui.css`) of the same name.
const PLATES: [&str; 3] = ["plate", "stand", "doily"];
const FEET: [&str; 3] = ["shoes", "boots", "paws"];
/// The build of the tiers: what tells one cake from another across the room, before its colours.
const SHAPES: [&str; 4] = ["round", "tall", "wide", "tower"];
const FLAVOURS: [&str; 6] = ["lemon", "honey", "berry", "grape", "sky", "mint"];
const PATTERNS: [&str; 4] = ["plain", "stripes", "dots", "checks"];
const FILLINGS: [&str; 4] = ["berry", "cream", "cherry", "grape"];
const FROSTINGS: [&str; 5] = ["cream", "berry", "lemon", "sky", "grape"];
const DRIPS: [&str; 3] = ["scallops", "drops", "ruffle"];
const PIPINGS: [&str; 4] = ["none", "beads", "shells", "rope"];
const SPRINKLINGS: [&str; 4] = ["none", "capsules", "pearls", "stars"];
const TOPPERS: [&str; 8] = ["cherry", "candles", "strawberry", "star", "heart", "flower", "rainbow", "flag"];
const ACCESSORIES: [&str; 6] = ["bow", "glasses", "freckles", "moustache", "lashes", "none"];
const GLOVES: [&str; 4] = ["cream", "cherry", "lemon", "sky"];
const PROPS: [&str; 6] = ["none", "balloon", "spoon", "lollipop", "wand", "pennant"];
/// The names of the bright tokens (`--accent-…`). A cherry, a strawberry, a flame, a rainbow and a
/// wooden spoon keep the colour they have in life.
/// "golden", not "gold": a whole string that is a CSS colour name reads as a colour literal to
/// design/check-literals.sh.
const ACCENTS: [&str; 7] = ["cherry", "leaf", "golden", "honey", "berry", "sky", "grape"];

/// The toppers too wide or tall to share a cake with something held up beside it.
const BIG_TOPPERS: [&str; 3] = ["candles", "rainbow", "flag"];

/// One layer of the recipe, for the design system to list (`cake ui parts`): the stream it rolls,
/// the parts it picks from (the very lists [`Look::of`] rolls), and where it is drawn.
pub struct Layer {
    pub name: &'static str,
    pub parts: &'static [&'static str],
    pub says: &'static str,
    /// what moves a roll on, or sets it aside; empty when nothing does
    pub clash: &'static str,
}

const SPONGE_CLASH: &str = "steps on past a flavour another sponge of the cake already has";
const NOT_A_SPONGE: &str = "steps on past the flavour of any of the cake's sponges";

/// Every layer a cake rolls, bottom to top.
pub const LAYERS: [Layer; 20] = [
    Layer { name: "plate", parts: &PLATES, says: "what the cake stands on", clash: "" },
    Layer { name: "feet", parts: &FEET, says: "its two feet, over the edge of the plate", clash: "" },
    Layer { name: "shape", parts: &SHAPES, says: "the build of its tiers: round, tall and narrow, wide and low, or a tower of steps; its slices are cut to the same build", clash: "" },
    Layer { name: "tiers", parts: &["2", "3"], says: "how many tiers are stacked; the bottom one always has room for the face", clash: "" },
    Layer { name: "sponge-1", parts: &FLAVOURS, says: "the flavour of the bottom tier; its cheeks follow it", clash: "" },
    Layer { name: "sponge-2", parts: &FLAVOURS, says: "the flavour of the second tier", clash: SPONGE_CLASH },
    Layer { name: "sponge-3", parts: &FLAVOURS, says: "the flavour of the third tier, when there is one", clash: SPONGE_CLASH },
    Layer { name: "pattern", parts: &PATTERNS, says: "the marks on the sponge", clash: "" },
    Layer { name: "filling", parts: &FILLINGS, says: "the line of filling round each tier", clash: NOT_A_SPONGE },
    Layer { name: "frosting", parts: &FROSTINGS, says: "the icing on each tier; the drip takes its colour", clash: NOT_A_SPONGE },
    Layer { name: "drip", parts: &DRIPS, says: "the shape of the icing that hangs over the edge", clash: "" },
    Layer { name: "piping", parts: &PIPINGS, says: "the piping round the foot of every tier that stands on another", clash: "" },
    Layer { name: "sprinkles", parts: &SPRINKLINGS, says: "the sprinkles on the sponge", clash: "" },
    Layer { name: "topper", parts: &TOPPERS, says: "what sits on top; the cake of the day wears a crown instead", clash: "" },
    Layer { name: "accessory", parts: &ACCESSORIES, says: "what the face wears", clash: "" },
    Layer { name: "gloves", parts: &GLOVES, says: "the colour of its arms and mittens", clash: "" },
    Layer { name: "prop", parts: &PROPS, says: "what its left hand holds", clash: "none under a topper too big to share with: candles, rainbow, flag; none on the cake of the day" },
    Layer { name: "trim", parts: &ACCENTS, says: "the colour of a star, heart, flower or flag on top, and of the bow", clash: "" },
    Layer { name: "hold", parts: &ACCENTS, says: "the colour of a balloon, lollipop, wand or pennant", clash: "" },
    Layer { name: "shoes", parts: &ACCENTS, says: "the colour of shoes and boots", clash: "" },
];

/// The four moods, each with slices that give it and what it does: live state, never the hash.
pub const MOODS: [(&str, &str, &str); 4] = [
    ("asleep", "no slices", "fast asleep, arms down"),
    ("eager", "every slice planned, none served", "wide awake, both arms up"),
    ("cheeky", "some slices served", "a wink and a wave"),
    ("proud", "every slice served", "beaming, both arms up"),
];

/// A rule the generator keeps, and the test that fails when it does not.
pub struct Rule {
    pub name: &'static str,
    pub says: &'static str,
    /// the file and the test's own name
    pub kept_by: (&'static str, &'static str),
}

/// The rules of a cake that a test holds. `crates/cake/tests/parts.rs` checks each test is there.
pub const RULES: [Rule; 10] = [
    Rule {
        name: "Same name, same cake",
        says: "the hash of the recipe, the layer and the name picks each part; nobody picks",
        kept_by: ("crates/cake/src/ui/art.rs", "the_same_name_always_gives_the_same_cake"),
    },
    Rule {
        name: "Hash or live state",
        says: "the hash decides who a cake is; its slices decide its mood, its cut and its scores",
        kept_by: ("crates/cake/src/ui/art.rs", "live_state_changes_the_pose_and_the_cut_and_never_who_the_cake_is"),
    },
    Rule {
        name: "A layer on its own",
        says: "each layer rolls its own stream; only a clash moves a roll on",
        kept_by: ("crates/cake/src/ui/art.rs", "every_listed_layer_is_the_one_a_cake_rolls"),
    },
    Rule {
        name: "Clashes",
        says: "three different sponges; frosting and filling are no sponge's flavour; a big topper leaves the hand empty",
        kept_by: ("crates/cake/src/ui/art.rs", "every_generated_cake_keeps_the_rules"),
    },
    Rule {
        name: "Contrast",
        says: "the ink keeps 4.5 to 1 on every part's colour",
        kept_by: ("crates/cake/src/ui/art.rs", "every_colour_part_has_a_rule_and_the_ink_shows_on_it"),
    },
    Rule {
        name: "Never a state's colour",
        says: "no part is a state's colour, and a sponge, the biggest part, is at least 0.08 from one in OKLab; the sign's lettering is left out",
        kept_by: ("design/gen-tokens.test.ts", "no part of a cake is a state's colour, and a sponge, the biggest part, is well away from one"),
    },
    Rule {
        name: "Face zone",
        says: "the face has its own place on the bottom tier; no pattern or sprinkle is strewn on it, and it has a least size",
        kept_by: ("crates/cake/src/ui/art.rs", "the_face_is_whole_on_the_bottom_tier_and_nothing_is_strewn_on_it"),
    },
    Rule {
        name: "The cut never takes the face",
        says: "a served slice is a piece of the top tier; the face is on the bottom one, so it is always whole",
        kept_by: ("crates/cake/src/ui/art.rs", "the_face_is_whole_on_the_bottom_tier_and_nothing_is_strewn_on_it"),
    },
    Rule {
        name: "Names, not colours",
        says: "a drawing holds the names of tokens and no colour of its own",
        kept_by: ("crates/cake/src/ui/art.rs", "a_cake_holds_no_colour_of_its_own_only_names"),
    },
    Rule {
        name: "Any number on a page",
        says: "a drawing has no id and no style of its own, so cakes on one page cannot collide",
        kept_by: ("crates/cake/src/ui/art.rs", "several_cakes_on_a_page_cannot_collide"),
    },
];

/// What one cake looks like, apart from its slices: the part each layer got.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Look {
    name: String,
    plate: &'static str,
    feet: &'static str,
    shape: &'static str,
    tiers: usize,
    sponge: [&'static str; 3],
    pattern: &'static str,
    filling: &'static str,
    frosting: &'static str,
    drip: &'static str,
    piping: &'static str,
    sprinkles: &'static str,
    topper: &'static str,
    accessory: &'static str,
    gloves: &'static str,
    prop: &'static str,
    trim: &'static str,
    hold: &'static str,
    shoes: &'static str,
    epic: bool,
}

impl Look {
    /// The cake of `name` (a repository, `owner/name`). The same name gives the same cake, always.
    pub fn of(name: &str) -> Look {
        let of = |layer: &str, list: &[&'static str]| list[roll(name, layer, list.len())];
        // three flavours, never the same one twice
        let first = of("sponge-1", &FLAVOURS);
        let second = roll_but(name, "sponge-2", &FLAVOURS, |p| p == first);
        let third = roll_but(name, "sponge-3", &FLAVOURS, |p| p == first || p == second);
        let sponge = [first, second, third];
        // the icing and the line of filling must show against every sponge they touch
        let frosting = roll_but(name, "frosting", &FROSTINGS, |p| sponge.contains(&p));
        let filling = roll_but(name, "filling", &FILLINGS, |p| sponge.contains(&p));
        let topper = of("topper", &TOPPERS);
        // one big thing a cake: a big topper leaves the hand empty
        let prop = if BIG_TOPPERS.contains(&topper) { "none" } else { of("prop", &PROPS) };
        Look {
            name: name.to_string(),
            plate: of("plate", &PLATES),
            feet: of("feet", &FEET),
            shape: of("shape", &SHAPES),
            tiers: 2 + roll(name, "tiers", 2),
            sponge,
            pattern: of("pattern", &PATTERNS),
            filling,
            frosting,
            drip: of("drip", &DRIPS),
            piping: of("piping", &PIPINGS),
            sprinkles: of("sprinkles", &SPRINKLINGS),
            topper,
            accessory: of("accessory", &ACCESSORIES),
            gloves: of("gloves", &GLOVES),
            prop,
            trim: of("trim", &ACCENTS),
            hold: of("hold", &ACCENTS),
            shoes: of("shoes", &ACCENTS),
            epic: false,
        }
    }

    /// The same cake, crowned, for the cake of the day: the crown takes the topper's place and the
    /// hands are empty. Every other layer is the cake's own. Only the cake of the day is crowned.
    pub fn epic(name: &str) -> Look {
        Look {
            topper: "crown",
            prop: "none",
            epic: true,
            ..Look::of(name)
        }
    }

    /// The same cake with one layer's part set, for the design system to show each part of a list.
    /// The shop never calls this: there, nobody picks. The part must be one of the layer's own, and
    /// a shown part may clash with the cake it is shown on, so what it clashes with steps aside.
    pub fn showing(mut self, layer: &str, part: &str) -> Option<Look> {
        let part = LAYERS.iter().find(|l| l.name == layer)?.parts.iter().find(|p| **p == part)?;
        // another part of `list` that is none of the cake's sponges
        let other = |list: &'static [&'static str], sponge: [&str; 3]| list.iter().find(|p| !sponge.contains(p)).copied();
        match layer {
            "plate" => self.plate = part,
            "feet" => self.feet = part,
            "shape" => self.shape = part,
            "tiers" => self.tiers = part.parse().ok()?,
            "sponge-1" | "sponge-2" | "sponge-3" => {
                let at = usize::from(layer.as_bytes()[7] - b'1');
                let was = std::mem::replace(&mut self.sponge[at], part);
                // the sponge that had this flavour takes the one it replaced
                if let Some(i) = (0..3).find(|i| *i != at && self.sponge[*i] == *part) {
                    self.sponge[i] = was;
                }
            }
            "pattern" => self.pattern = part,
            "filling" => self.filling = part,
            "frosting" => self.frosting = part,
            "drip" => self.drip = part,
            "piping" => self.piping = part,
            "sprinkles" => self.sprinkles = part,
            "topper" => self.topper = part,
            "accessory" => self.accessory = part,
            "gloves" => self.gloves = part,
            "prop" => self.prop = part,
            "trim" => (self.trim, self.topper) = (part, "star"),
            "hold" => (self.hold, self.prop) = (part, "balloon"),
            "shoes" => (self.shoes, self.feet) = (part, "shoes"),
            _ => return None,
        }
        if layer == "filling" || layer == "frosting" {
            // a sponge of this flavour moves to one no sponge, filling or frosting of the cake has
            for i in 0..3 {
                if self.sponge[i] == *part {
                    let taken = [self.sponge[0], self.sponge[1], self.sponge[2], self.filling, self.frosting];
                    self.sponge[i] = FLAVOURS.into_iter().find(|f| !taken.contains(f))?;
                }
            }
        }
        if layer != "filling" && self.sponge.contains(&self.filling) {
            self.filling = other(&FILLINGS, self.sponge)?;
        }
        if layer != "frosting" && self.sponge.contains(&self.frosting) {
            self.frosting = other(&FROSTINGS, self.sponge)?;
        }
        if BIG_TOPPERS.contains(&self.topper) {
            if matches!(layer, "prop" | "hold") {
                self.topper = "cherry";
            } else {
                self.prop = "none";
            }
        }
        // the third sponge shows only on a third tier
        if layer == "sponge-3" {
            self.tiers = 3;
        }
        Some(self)
    }

    /// The part of one layer of [`LAYERS`].
    #[cfg(test)]
    fn part(&self, layer: &str) -> Option<&'static str> {
        Some(match layer {
            "plate" => self.plate,
            "feet" => self.feet,
            "shape" => self.shape,
            "tiers" => if self.tiers == 2 { "2" } else { "3" },
            "sponge-1" => self.sponge[0],
            "sponge-2" => self.sponge[1],
            "sponge-3" => self.sponge[2],
            "pattern" => self.pattern,
            "filling" => self.filling,
            "frosting" => self.frosting,
            "drip" => self.drip,
            "piping" => self.piping,
            "sprinkles" => self.sprinkles,
            "topper" => self.topper,
            "accessory" => self.accessory,
            "gloves" => self.gloves,
            "prop" => self.prop,
            "trim" => self.trim,
            "hold" => self.hold,
            "shoes" => self.shoes,
            _ => return None,
        })
    }

    /// The parts as attributes of the svg: `ui.css` hangs the colours, the patterns' strength and
    /// the motion on these. Every value is one of the words above, never text from outside.
    fn data(&self) -> String {
        format!(
            " data-recipe=\"{RECIPE}\" data-shape=\"{}\" data-sponge=\"{}\" data-sponge-2=\"{}\" data-sponge-3=\"{}\" data-pattern=\"{}\" data-filling=\"{}\" data-frosting=\"{}\" data-gloves=\"{}\" data-topper=\"{}\" data-prop=\"{}\" data-trim=\"{}\" data-hold=\"{}\" data-shoes=\"{}\"",
            self.shape,
            self.sponge[0],
            self.sponge[1],
            self.sponge[2],
            self.pattern,
            self.filling,
            self.frosting,
            self.gloves,
            self.topper,
            self.prop,
            self.trim,
            self.hold,
            self.shoes
        )
    }
}

/// One named layer of a drawing: the group `ui.css` hooks on, and the part it holds. Nothing has an
/// `id`, so any number of cakes share a page.
fn layer(name: &str, part: &str, body: &str) -> String {
    if body.is_empty() {
        return String::new();
    }
    format!("<g class=\"l-{name}\" data-part=\"{part}\">{body}</g>")
}

/// One tier: the half-widths of its top, and the height of its top and of its foot.
struct Tier {
    rx: f64,
    ry: f64,
    top: f64,
    bot: f64,
}

/// The tiers of a cake of `shape`, `n` high, bottom first. Every bottom tier stands on the plate
/// and is tall and wide enough for a whole face between its icing and its filling; the shape sets
/// how wide and tall each tier is, so a round cake, a tall one, a wide one and a tower are told apart
/// by their outline alone. The cut is always in the top tier, so a served slice never takes a piece
/// of the face.
fn tiers(shape: &str, n: usize) -> Vec<Tier> {
    let t = |rx: f64, ry: f64, top: f64, bot: f64| Tier { rx, ry, top, bot };
    match (shape, n) {
        ("tall", 2) => vec![t(41.0, 12.0, 49.0, 92.0), t(29.0, 9.0, 23.0, 48.0)],
        ("tall", _) => vec![t(41.0, 12.0, 49.0, 92.0), t(31.0, 9.0, 36.0, 48.0), t(21.0, 7.0, 22.0, 35.0)],
        ("wide", 2) => vec![t(52.0, 14.0, 63.0, 92.0), t(38.0, 11.0, 41.0, 62.0)],
        ("wide", _) => vec![t(52.0, 14.0, 63.0, 92.0), t(41.0, 11.0, 50.0, 62.0), t(28.0, 9.0, 36.0, 49.0)],
        ("tower", 2) => vec![t(46.0, 12.0, 60.0, 92.0), t(27.0, 8.0, 28.0, 59.0)],
        ("tower", _) => vec![t(46.0, 12.0, 60.0, 92.0), t(32.0, 9.0, 45.0, 59.0), t(19.0, 6.0, 28.0, 44.0)],
        (_, 2) => vec![t(48.0, 13.0, 55.0, 92.0), t(33.0, 10.0, 29.0, 54.0)],
        _ => vec![t(48.0, 13.0, 55.0, 92.0), t(36.0, 10.0, 41.0, 54.0), t(24.0, 8.0, 24.0, 40.0)],
    }
}

/// The face zone of the bottom tier, left, top, right, bottom: nothing but the face is drawn here.
const FACE_ZONE: (f64, f64, f64, f64) = (34.0, 74.5, 86.0, 98.5);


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
        "<path class=\"sparkle\" d=\"M{} {} L{} {} L{} {} L{} {} L{} {} L{} {} L{} {} L{} {} Z\" fill=\"var(--accent-golden)\" stroke=\"{INK}\" stroke-width=\"1.1\" stroke-linejoin=\"round\"/>",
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
        "<path d=\"M{} {} C{} {} {} {} {} {} C{} {} {} {} {} {} Z\" fill=\"{fill}\" stroke=\"{INK}\" stroke-width=\"1.4\" stroke-linejoin=\"round\"/>",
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

/// A cream rim, to draw under a `shape` outlined in ink: the ink is dark on both pages, so it is the
/// rim that shows the shape's edge on the dark one.
fn cream_rim(shape: &str, width: f64) -> String {
    format!("<{shape} fill=\"{CREAM}\" stroke=\"{CREAM}\" stroke-width=\"{}\" stroke-linejoin=\"round\"/>", n(width))
}

/// What sits on top, standing on (`CX`, `y`).
fn topping(kind: &str, y: f64) -> String {
    match kind {
        "cherry" => format!(
            "<path d=\"M{CX} {y0} q3 -6 7 -7\" fill=\"none\" stroke=\"{CREAM}\" stroke-width=\"3.8\" stroke-linecap=\"round\"/><path d=\"M{CX} {y0} q3 -6 7 -7\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"1.4\" stroke-linecap=\"round\"/><circle cx=\"{CX}\" cy=\"{}\" r=\"5.5\" fill=\"var(--accent-cherry)\" stroke=\"{INK}\" stroke-width=\"1.7\"/>",
            n(y - 4.0),
            y0 = n(y - 9.0)
        ),
        "candles" => {
            let mut s = String::new();
            for dx in [-9.0, 0.0, 9.0] {
                let stick = format!("rect x=\"{}\" y=\"{}\" width=\"3\" height=\"10\"", n(CX + dx - 1.5), n(y - 11.0));
                let flame = format!("circle cx=\"{}\" cy=\"{}\" r=\"2.5\"", n(CX + dx), n(y - 14.0));
                s += &cream_rim(&stick, 3.2);
                s += &cream_rim(&flame, 3.2);
                s += &format!(
                    "<{stick} fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.1\"/><{flame} fill=\"var(--accent-honey)\" stroke=\"{INK}\" stroke-width=\"1.1\"/>"
                );
            }
            s
        }
        "strawberry" => format!(
            "<path d=\"M54 {} Q60 {} 66 {} Q64 {} 60 {} Q56 {} 54 {} Z\" fill=\"var(--accent-cherry)\" stroke=\"{INK}\" stroke-width=\"1.7\" stroke-linejoin=\"round\"/><circle cx=\"{CX}\" cy=\"{}\" r=\"2.5\" fill=\"var(--accent-leaf)\" stroke=\"{INK}\" stroke-width=\"1.1\"/>",
            n(y - 8.0),
            n(y - 14.0),
            n(y - 8.0),
            n(y + 1.0),
            n(y + 2.0),
            n(y + 1.0),
            n(y - 8.0),
            n(y - 11.0)
        ),
        "star" => star(CX, y - 6.0, 7.5, TRIM, 1.4),
        "flower" => {
            let mut s = String::new();
            for i in 0..5 {
                let a = PI * (f64::from(i) / 2.5) - PI / 2.0;
                s += &format!(
                    "<circle cx=\"{}\" cy=\"{}\" r=\"4\" fill=\"{TRIM}\" stroke=\"{INK}\" stroke-width=\"1.4\"/>",
                    n(CX + 4.6 * a.cos()),
                    n(y - 7.0 + 4.6 * a.sin())
                );
            }
            s + &format!("<circle cx=\"{CX}\" cy=\"{}\" r=\"3\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.1\"/>", n(y - 7.0))
        }
        "rainbow" => {
            let mut s = format!(
                "<path d=\"M{} {y0} A10.5 10.5 0 0 1 {} {y0}\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"11.2\" stroke-linecap=\"butt\"/>",
                n(CX - 10.5),
                n(CX + 10.5),
                y0 = n(y)
            );
            for (r, colour) in [(13.5, "var(--accent-cherry)"), (10.5, "var(--accent-golden)"), (7.5, "var(--accent-sky)")] {
                s += &format!(
                    "<path d=\"M{} {y0} A{r0} {r0} 0 0 1 {} {y0}\" fill=\"none\" stroke=\"{colour}\" stroke-width=\"3.2\"/>",
                    n(CX - r),
                    n(CX + r),
                    y0 = n(y),
                    r0 = n(r)
                );
            }
            s
        }
        "flag" => format!(
            "<path d=\"M{CX} {} V{}\" stroke=\"var(--page-line)\" stroke-width=\"2.5\" stroke-linecap=\"round\"/><path d=\"M{CX} {} l13 4.5 l-13 4.5 Z\" fill=\"{TRIM}\" stroke=\"{INK}\" stroke-width=\"1.4\" stroke-linejoin=\"round\"/>",
            n(y + 1.0),
            n(y - 17.0),
            n(y - 17.0)
        ),
        "crown" => crown(y),
        _ => heart(CX, y - 9.0, 4.0, TRIM),
    }
}

/// The crown of the cake of the day, standing on (`CX`, `y`).
fn crown(y: f64) -> String {
    let mut s = format!(
        "<path d=\"M49 {} L47 {} L53.5 {} L60 {} L66.5 {} L73 {} L71 {} Z\" fill=\"var(--crown)\" stroke=\"{INK}\" stroke-width=\"1.7\" stroke-linejoin=\"round\"/>",
        n(y),
        n(y - 12.0),
        n(y - 6.0),
        n(y - 15.0),
        n(y - 6.0),
        n(y - 12.0),
        n(y)
    );
    for (x, dy, fill) in [(47.0, 12.0, "var(--accent-berry)"), (60.0, 15.0, "var(--accent-sky)"), (73.0, 12.0, "var(--accent-berry)")] {
        s += &format!(
            "<circle cx=\"{}\" cy=\"{}\" r=\"2.6\" fill=\"{fill}\" stroke=\"{INK}\" stroke-width=\"1.1\"/>",
            n(x),
            n(y - dy)
        );
    }
    s
}

/// The icing that hangs over the front of a tier, from angle `from` round the front to `to` (both
/// between 0 and a half turn). Every kind ends where the next tier's would, and over the face none
/// hangs lower than the top of the face zone.
fn drips(t: &Tier, from: f64, to: f64, kind: &str) -> String {
    let span = to - from;
    if span < 0.2 {
        return String::new();
    }
    let per = if kind == "ruffle" { PI / 13.0 } else { PI / 8.0 };
    let steps = ((span / per).round() as usize).max(1);
    let (x0, y0) = rim(t, to, 0.0);
    let mut d = format!("M{} {}", n(x0), n(y0));
    for k in 1..=steps {
        // from the left end back to the right, each one hanging below the rim
        let a = to - span * (k as f64) / (steps as f64);
        let (x, y) = rim(t, a, 0.0);
        let mid = rim(t, a + span / (steps as f64) / 2.0, 0.0);
        let hang = match kind {
            "drops" if k % 2 == 0 => 2.5,
            "drops" => 5.5,
            "ruffle" => 4.0,
            _ => 5.5,
        };
        // a quadratic curve reaches half way to its control point
        d += &format!(" Q{} {} {} {}", n(mid.0), n(mid.1 + hang * 2.0), n(x), n(y));
    }
    d += &format!(" A{} {} 0 0 1 {} {} Z", n(t.rx), n(t.ry), n(x0), n(y0));
    format!("<path d=\"{d}\" fill=\"{DRIP}\" stroke=\"{INK}\" stroke-width=\"1.4\" stroke-linejoin=\"round\"/>")
}

/// A spot on the front of a tier at angle `a`, `down` below its top, if the tier is whole there
/// (between `from` and `to`) and, on the bottom tier, it is clear of the face.
fn spot(t: &Tier, a: f64, down: f64, from: f64, to: f64) -> Option<(f64, f64)> {
    let (x, y) = rim(t, a, down);
    let (l, u, r, b) = FACE_ZONE;
    let on_face = x > l - 3.0 && x < r + 3.0 && y > u - 3.0 && y < b + 3.0;
    (a > from + 0.14 && a < to - 0.14 && !on_face).then_some((x, y))
}

/// The marks on a tier's sponge, all in one colour whose strength is `ui.css`'s to set.
fn pattern(t: &Tier, from: f64, to: f64, kind: &str) -> String {
    let h = t.bot - t.top;
    let mut s = String::new();
    let cols = if t.rx > 40.0 { 15 } else { 10 };
    for c in 1..cols {
        let a = PI * f64::from(c) / f64::from(cols);
        if kind == "stripes" {
            if let (Some((x, y)), Some(_)) = (spot(t, a, 6.0, from, to), spot(t, a, h * 0.5, from, to)) {
                s += &format!("<path d=\"M{} {} V{}\" fill=\"none\" stroke=\"{CREAM}\" stroke-width=\"3\"/>", n(x), n(y), n(y + h - 7.0));
            }
            continue;
        }
        let rows = if h > 30.0 { 4 } else { 2 };
        for r in 0..rows {
            if (c + r) % 2 == 0 {
                continue;
            }
            let down = 9.0 + (h - 14.0) * f64::from(r) / f64::from(rows - 1).max(1.0);
            let Some((x, y)) = spot(t, a, down, from, to) else {
                continue;
            };
            s += &match kind {
                "dots" => format!("<circle cx=\"{}\" cy=\"{}\" r=\"1.9\" fill=\"{CREAM}\"/>", n(x), n(y)),
                _ => format!("<rect x=\"{}\" y=\"{}\" width=\"4.4\" height=\"4.4\" fill=\"{CREAM}\"/>", n(x - 2.2), n(y - 2.2)),
            };
        }
    }
    s
}

/// The sprinkles on a tier: where they fall and their colours come from their own stream.
fn sprinkling(t: &Tier, from: f64, to: f64, look: &Look, tier: usize) -> String {
    let h = t.bot - t.top;
    let mut s = String::new();
    if look.sprinkles == "none" {
        return s;
    }
    let count = if tier == 0 { 8 } else { 5 };
    for k in 0..count {
        let bits = hash(&format!("{RECIPE}/sprinkles/{tier}/{k}/{}", look.name));
        let a = PI * (0.08 + 0.84 * (k as f64) / f64::from(count - 1));
        let down = h * (0.42 + 0.1 * (bits % 4) as f64);
        let Some((x, y)) = spot(t, a, down, from, to) else {
            continue;
        };
        let fill = SPRINKLE[(bits >> 8) as usize % 5];
        s += &match look.sprinkles {
            "capsules" => {
                let tilt = if bits >> 16 & 1 == 0 { 1.6 } else { -1.6 };
                format!(
                    "<path d=\"M{} {} L{} {}\" stroke=\"{INK}\" stroke-width=\"3.4\" stroke-linecap=\"round\"/><path d=\"M{} {} L{} {}\" stroke=\"{fill}\" stroke-width=\"2.2\" stroke-linecap=\"round\"/>",
                    n(x - 1.8),
                    n(y - tilt),
                    n(x + 1.8),
                    n(y + tilt),
                    n(x - 1.8),
                    n(y - tilt),
                    n(x + 1.8),
                    n(y + tilt)
                )
            }
            "pearls" => format!("<circle cx=\"{}\" cy=\"{}\" r=\"2\" fill=\"{fill}\" stroke=\"{INK}\" stroke-width=\"0.8\"/>", n(x), n(y)),
            _ => star(x, y, 3.4, fill, 0.8),
        };
    }
    s
}

/// The piping round the foot of a tier that stands on another, from the left round to the right.
fn piping(t: &Tier, from: f64, to: f64, kind: &str) -> String {
    let h = t.bot - t.top;
    let mut s = String::new();
    if kind == "none" || to - from < 0.3 {
        return s;
    }
    let steps = ((to - from) * t.rx / 6.0).round().max(2.0) as usize;
    for k in 0..=steps {
        let a = from + (to - from) * (k as f64) / (steps as f64);
        let (x, y) = rim(t, a, h);
        s += &match kind {
            "beads" => format!("<circle cx=\"{}\" cy=\"{}\" r=\"2.6\" fill=\"{ICING}\" stroke=\"{INK}\" stroke-width=\"1.0\"/>", n(x), n(y)),
            "shells" => format!(
                "<path d=\"M{} {} q3.2 -6.4 6.4 0 q-3.2 3 -6.4 0 Z\" fill=\"{ICING}\" stroke=\"{INK}\" stroke-width=\"1.0\" stroke-linejoin=\"round\"/>",
                n(x - 3.2),
                n(y + 1.0)
            ),
            _ => format!(
                "<ellipse cx=\"{x}\" cy=\"{y}\" rx=\"3.6\" ry=\"2.1\" transform=\"rotate(-30 {x} {y})\" fill=\"{ICING}\" stroke=\"{INK}\" stroke-width=\"1.0\"/>",
                x = n(x),
                y = n(y)
            ),
        };
    }
    s
}

/// The front of a tier from angle `from` to `to` (both between 0 and a half turn): its sponge, its
/// pattern, its line of filling and its sprinkles, each its own layer.
fn side(t: &Tier, from: f64, to: f64, look: &Look, tier: usize) -> String {
    if to - from < 0.02 {
        return String::new();
    }
    let h = t.bot - t.top;
    let (ax, ay) = rim(t, from, 0.0);
    let (bx, by) = rim(t, to, 0.0);
    let sponge = SPONGE[tier];
    let body = format!(
        "<path d=\"M{} {} A{} {} 0 0 1 {} {} V{} A{} {} 0 0 0 {} {} Z\" fill=\"{sponge}\" stroke=\"{INK}\" stroke-width=\"1.7\" stroke-linejoin=\"round\"/>",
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
    // flat shading, as the old films painted it: one even shade down the right of the tier, and
    // one cream stroke of light down the left; no gradients
    let mut body = body;
    let (s0, s1) = (from.max(0.0), to.min(PI * 0.24));
    if s1 - s0 > 0.02 {
        let (ax, ay) = rim(t, s0, 0.0);
        let (bx, by) = rim(t, s1, 0.0);
        body += &format!(
            "<path class=\"shade\" d=\"M{} {} A{} {} 0 0 1 {} {} V{} A{} {} 0 0 0 {} {} Z\" fill=\"{INK}\" fill-opacity=\"0.13\"/>",
            n(ax),
            n(ay),
            n(t.rx),
            n(t.ry),
            n(bx),
            n(by),
            n(by + h - 1.0),
            n(t.rx),
            n(t.ry),
            n(ax),
            n(ay + h - 1.0)
        );
    }
    let gleam = PI * 0.86;
    if gleam > from + 0.03 && gleam < to - 0.03 {
        let (x, y) = rim(t, gleam, 4.0);
        body += &format!(
            "<path class=\"gleam\" d=\"M{} {} V{}\" fill=\"none\" stroke=\"{CREAM}\" stroke-width=\"1.8\" stroke-linecap=\"round\" stroke-opacity=\"0.8\"/>",
            n(x),
            n(y),
            n(y + (h - 12.0).max(3.0))
        );
    }
    let inset = 0.04_f64.min((to - from) / 4.0);
    // on the bottom tier the filling runs under the face, near the foot
    let low = if tier == 0 { h - 3.6 } else { h * 0.72 };
    let (fx, fy) = rim(t, from + inset, low);
    let (gx, gy) = rim(t, to - inset, low);
    let filling = format!(
        "<path d=\"M{} {} A{} {} 0 0 1 {} {}\" fill=\"none\" stroke=\"{FILLING}\" stroke-width=\"3.4\"/>",
        n(fx),
        n(fy),
        n(t.rx),
        n(t.ry),
        n(gx),
        n(gy)
    );
    let marks = if look.pattern == "plain" { String::new() } else { pattern(t, from, to, look.pattern) };
    layer("sponge", look.sponge[tier], &body)
        + &layer("pattern", look.pattern, &marks)
        + &layer("filling", look.filling, &filling)
        + &layer("sprinkles", look.sprinkles, &sprinkling(t, from, to, look, tier))
}

/// A five-pointed star round (`x`, `y`).
fn star(x: f64, y: f64, r: f64, fill: &str, edge: f64) -> String {
    let mut pts = String::new();
    for i in 0..10 {
        let r = if i % 2 == 0 { r } else { r * 0.43 };
        let a = PI * (f64::from(i) / 5.0) - PI / 2.0;
        pts += &format!("{},{} ", n(x + r * a.cos()), n(y + r * a.sin()));
    }
    format!(
        "<polygon points=\"{}\" fill=\"{fill}\" stroke=\"{INK}\" stroke-width=\"{}\" stroke-linejoin=\"round\"/>",
        pts.trim_end(),
        n(edge)
    )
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
        "<path d=\"M{CX} {} L{} {} L{} {} L{CX} {} Z\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"1.7\" stroke-linejoin=\"round\"/>",
        n(t.top),
        n(x),
        n(y),
        n(x),
        n(y + h),
        n(t.bot)
    )
}

/// How a cake feels: where its slices stand, as a face.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mood {
    /// no slices: fast asleep
    Asleep,
    /// every slice planned, none served: wide awake, arms up
    Eager,
    /// some served: a wink and a wave
    Cheeky,
    /// all served: beaming
    Proud,
}

impl Mood {
    /// The `data-mood` of a drawing, which the stylesheet's motion reads.
    fn name(self) -> &'static str {
        match self {
            Mood::Asleep => "asleep",
            Mood::Eager => "eager",
            Mood::Cheeky => "cheeky",
            Mood::Proud => "proud",
        }
    }
}

fn mood(slices: &[SliceState]) -> Mood {
    let served = slices.iter().filter(|x| **x == SliceState::Served).count();
    match (served, slices.len()) {
        (_, 0) => Mood::Asleep,
        (0, _) => Mood::Eager,
        (s, n) if s == n => Mood::Proud,
        _ => Mood::Cheeky,
    }
}

/// A part in words, for a screen reader; nothing for a part that is not there.
fn part_told(part: &str) -> Option<&'static str> {
    Some(match part {
        "bow" => "a bow",
        "glasses" => "round glasses",
        "freckles" => "freckles",
        "moustache" => "a curly moustache",
        "lashes" => "long eyelashes",
        "balloon" => "a balloon",
        "spoon" => "a spoon",
        "lollipop" => "a lollipop",
        "wand" => "a star wand",
        "pennant" => "a little flag",
        "crown" => "a crown",
        _ => return None,
    })
}

/// The mascot in words, for a screen reader: it matches the drawing.
pub fn cake_told(slices: &[SliceState], look: &Look) -> String {
    let build = match look.shape {
        "tall" => "tall",
        "wide" => "wide",
        "tower" => "stepped",
        _ => "round",
    };
    let high = if look.tiers == 2 { "two" } else { "three" };
    let crown = if look.epic { ", a crown" } else { "" };
    let who = format!("a {build} {high}-tier cake with a face{crown}");
    let mut with = String::new();
    if let Some(wears) = part_told(look.accessory) {
        with += &format!(" and {wears}");
    }
    if let Some(holds) = part_told(look.prop) {
        with += &format!(", holding {holds}");
    }
    let does = match mood(slices) {
        Mood::Asleep => "fast asleep",
        Mood::Eager => "wide awake, ready to be sliced",
        Mood::Cheeky => "winking and grinning, with slices gone",
        Mood::Proud => "beaming, with every slice served",
    };
    format!("The drawing: {who}{with}, {does}.")
}

/// Where a slice stands as a pull request: what a card's sticker and badge say. The sticker's
/// icing colour is the state (`.st-<class>` in `ui.css`), and the badge beside it says the same in
/// words, so no state is told by colour alone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PrState {
    /// in the plan, no pull request yet
    Planned,
    Draft,
    Open,
    Merged,
    /// checks on the head commit are failing
    Failing,
}

impl PrState {
    /// The state as one lowercase word: the badge, and the first words of a card's name.
    pub fn word(self) -> &'static str {
        match self {
            PrState::Planned => "planned",
            PrState::Draft => "draft",
            PrState::Open => "open",
            PrState::Merged => "merged",
            PrState::Failing => "failing",
        }
    }
}

/// A small slice sticker for a pull request card: a wedge of cake whose icing is the state's
/// colour (the stylesheet's `.st-<word>`); a planned one is drawn dashed, as the big planned slice
/// is. Decoration: the badge beside it says the state.
pub fn pr_sticker(state: PrState) -> String {
    format!(
        "<svg class=\"sticker st-{}\" viewBox=\"0 0 40 32\" aria-hidden=\"true\" focusable=\"false\"><path class=\"cut\" d=\"M4 22 L36 11 V26 Q36 29 33 29 H7 Q4 29 4 26 Z\"/><path class=\"ice\" d=\"M4 22 L36 11 V17 Q32 21 28 17 Q25 23 21 19 Q16 25 12 20 Q8 23 4 20 Z\"/><circle class=\"spr\" cx=\"14\" cy=\"19\" r=\"1.4\"/><circle class=\"spr\" cx=\"24\" cy=\"15\" r=\"1.4\"/><circle class=\"spr\" cx=\"31\" cy=\"13.5\" r=\"1.4\"/></svg>",
        state.word()
    )
}

/// One open eye: cream with an ink edge, and a pie-cut pupil, a round pupil with a wedge taken out
/// at the top left for its shine, as the cartoons of the old educational films drew them.
fn eye(x: f64, y: f64, r: f64) -> String {
    let (px, py, pr) = (x + r * 0.1, y + r * 0.1, r * 0.64);
    // the wedge, from the middle of the pupil out between these two angles (up and to the left)
    let (a0, a1) = (PI * 1.08, PI * 1.38);
    format!(
        "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.3\"/><path d=\"M{} {} L{} {} A{r1} {r1} 0 1 1 {} {} Z\" fill=\"{INK}\"/>",
        n(x),
        n(y),
        n(r),
        n(px),
        n(py),
        n(px + pr * a1.cos()),
        n(py + pr * a1.sin()),
        n(px + pr * a0.cos()),
        n(py + pr * a0.sin()),
        r1 = n(pr)
    )
}

/// A line drawn twice, a cream edge under the ink, so it shows on any sponge and on the dark page.
fn edged(d: &str, width: f64) -> String {
    format!(
        "<path d=\"{d}\" fill=\"none\" stroke=\"{CREAM}\" stroke-width=\"{}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/><path d=\"{d}\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"{}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
        n(width + 2.2),
        n(width)
    )
}

/// A closed eye: a lid curving up (glad) or down (asleep).
fn lid(x: f64, y: f64, r: f64, up: bool) -> String {
    let dip = if up { -r * 1.5 } else { r * 1.2 };
    edged(
        &format!("M{} {} q{} {} {} 0", n(x - r), n(y - dip * 0.25), n(r), n(dip), n(r * 2.0)),
        1.8,
    )
}

/// A grinning mouth with a tongue, its top lip centred on (`x`, `y`), `w` its half-width.
fn grin(x: f64, y: f64, w: f64) -> String {
    format!(
        "<path d=\"M{} {} Q{} {} {} {} Q{} {} {} {} Z\" fill=\"{INK}\" stroke=\"{CREAM}\" stroke-width=\"2.4\" paint-order=\"stroke\" stroke-linejoin=\"round\"/><path d=\"M{} {} q{} {} {} 0 q{} {} {} 0 Z\" fill=\"var(--tongue)\"/>",
        n(x - w),
        n(y),
        n(x),
        n(y + w * 0.35),
        n(x + w),
        n(y),
        n(x),
        n(y + w * 2.3),
        n(x - w),
        n(y),
        n(x - w * 0.45),
        n(y + w * 0.85),
        n(w * 0.45),
        n(-w * 0.35),
        n(w * 0.9),
        n(-w * 0.45),
        n(w * 0.5),
        n(-w * 0.9)
    )
}

/// The face of a cake, its eyes on the line `y` either side of `x`.
struct Face {
    x: f64,
    y: f64,
    /// from the middle to each eye
    gap: f64,
    /// an eye's radius
    r: f64,
    /// from the eyes down to the mouth
    drop: f64,
}

fn face(f: &Face, mood: Mood, wears: &str) -> String {
    let (l, r, m) = (f.x - f.gap, f.x + f.gap, f.y + f.drop);
    let mut s = String::new();
    for x in [l - f.r * 0.9, r + f.r * 0.9] {
        s += &format!(
            "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"var(--c-cheeks)\" stroke=\"{CREAM}\" stroke-width=\"1\"/>",
            n(x),
            n(f.y + f.r * 1.45),
            n(f.r * 0.5)
        );
    }
    // the lenses of round glasses, behind the eyes
    if wears == "glasses" {
        for x in [l, r] {
            s += &format!(
                "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.3\"/>",
                n(x),
                n(f.y),
                n(f.r * 1.55)
            );
        }
    }
    s += "<g class=\"eyes\">";
    s += &match mood {
        Mood::Asleep => lid(l, f.y, f.r * 0.9, false) + &lid(r, f.y, f.r * 0.9, false),
        Mood::Eager => eye(l, f.y, f.r * 1.1) + &eye(r, f.y, f.r * 1.1),
        Mood::Cheeky => eye(l, f.y, f.r) + &lid(r, f.y, f.r * 0.9, true),
        Mood::Proud => lid(l, f.y, f.r, true) + &lid(r, f.y, f.r, true),
    };
    s += "</g>";
    match wears {
        // a bow, beside the left eye
        "bow" => {
            let (x, y) = (l - f.r * 2.0, f.y - f.r * 1.6);
            s += &format!(
                "<path d=\"M{x0} {y0} l-7 -4.6 v9.2 Z M{x0} {y0} l7 -4.6 v9.2 Z\" fill=\"none\" stroke=\"{CREAM}\" stroke-width=\"3.6\" stroke-linejoin=\"round\"/><path d=\"M{x0} {y0} l-7 -4.6 v9.2 Z M{x0} {y0} l7 -4.6 v9.2 Z\" fill=\"{TRIM}\" stroke=\"{INK}\" stroke-width=\"1.3\" stroke-linejoin=\"round\"/><circle cx=\"{x0}\" cy=\"{y0}\" r=\"2.3\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.0\"/>",
                x0 = n(x),
                y0 = n(y)
            );
        }
        // the bridge of the glasses
        "glasses" => {
            s += &format!(
                "<path d=\"M{} {} L{} {}\" stroke=\"{INK}\" stroke-width=\"1.2\"/>",
                n(l + f.r * 1.55),
                n(f.y),
                n(r - f.r * 1.55),
                n(f.y)
            );
        }
        // freckles
        "freckles" => {
            for x in [l - f.r * 0.9, r + f.r * 0.9] {
                for (dx, dy) in [(-1.5, 0.0), (1.5, 0.0), (0.0, 1.8)] {
                    s += &format!(
                        "<circle cx=\"{}\" cy=\"{}\" r=\"0.7\" fill=\"{INK}\"/>",
                        n(x + dx),
                        n(f.y + f.r * 1.4 + dy)
                    );
                }
            }
        }
        // long eyelashes: three on the outside of each eye
        "lashes" => {
            for (x, side) in [(l, -1.0), (r, 1.0)] {
                for (dx, dy) in [(0.45, -1.0), (0.85, -0.7), (1.05, -0.25)] {
                    s += &format!(
                        "<path d=\"M{} {} l{} {}\" stroke=\"{INK}\" stroke-width=\"1.1\" stroke-linecap=\"round\"/>",
                        n(x + side * dx * f.r),
                        n(f.y + dy * f.r),
                        n(side * dx * 2.6),
                        n(dy * 2.6)
                    );
                }
            }
        }
        _ => {}
    }
    s += &match mood {
        Mood::Asleep => format!(
            "<circle cx=\"{}\" cy=\"{}\" r=\"2\" fill=\"{INK}\" stroke=\"{CREAM}\" stroke-width=\"1.2\"/>",
            n(f.x),
            n(m + 1.5)
        ),
        Mood::Eager => grin(f.x, m - 1.5, 5.0),
        Mood::Cheeky => edged(&format!("M{} {} q7 7.5 13 -2", n(f.x - 6.5), n(m - 1.0)), 2.1),
        Mood::Proud => grin(f.x, m - 2.5, 7.0),
    };
    if wears == "moustache" {
        s += &format!(
            "<path d=\"M{x} {y} c-2 -3 -6 -2.5 -7 0 c-1 1.5 -3 1 -3.5 -.5 c-.5 4 6 5 10.5 2 c4.5 3 11 2 10.5 -2 c-.5 1.5 -2.5 2 -3.5 .5 c-1 -2.5 -5 -3 -7 0 Z\" fill=\"{INK}\" stroke=\"{CREAM}\" stroke-width=\"0.8\" stroke-linejoin=\"round\"/>",
            x = n(f.x),
            y = n(m - 4.6)
        );
    }
    s
}

/// The way an arm from (`x`, `y`) to `dx`, `dy` away leaves its end, one long: the hand goes on
/// along it.
fn wrist(dx: f64, dy: f64) -> (f64, f64) {
    // the end less the curve's second control point, (-0.4 dx, 0.75 dy)
    let (ux, uy) = (dx * 1.4, dy * 0.25);
    let len = ux.hypot(uy).max(0.001);
    (ux / len, uy / len)
}

/// How far the middle of a mitten is past the end of its arm.
const MITTEN_OUT: f64 = 3.4;
/// A mitten's radius.
const MITTEN_R: f64 = 4.3;

/// Where the mitten of an arm from (`x`, `y`) to `dx`, `dy` away is: what the hand holds is here.
fn hand(x: f64, y: f64, dx: f64, dy: f64) -> (f64, f64) {
    let (ux, uy) = wrist(dx, dy);
    (x + dx + ux * MITTEN_OUT, y + dy + uy * MITTEN_OUT)
}

/// One arm in the rubber-hose way of old cartoons: an even tube in a lazy S with no elbow, from the
/// cake's side out to a big round mitten with a thumb and a cuff.
fn arm(x: f64, y: f64, dx: f64, dy: f64, class: &str) -> String {
    let d = format!(
        "M{} {} c{} {} {} {} {} {}",
        n(x),
        n(y),
        n(dx * 1.6),
        n(dy * 0.05),
        n(-dx * 0.4),
        n(dy * 0.75),
        n(dx),
        n(dy)
    );
    let (ux, uy) = wrist(dx, dy);
    let (mx, my) = hand(x, y, dx, dy);
    // the thumb, on the upper side of the mitten
    let side = if dx < 0.0 { 1.0 } else { -1.0 };
    let (px, py) = (-uy * side, ux * side);
    let (tx, ty) = (mx + px * 3.6 - ux * 0.8, my + py * 3.6 - uy * 0.8);
    // the cuff, across the wrist
    let (cx, cy) = (x + dx + ux * 0.6, y + dy + uy * 0.6);
    let cuff = format!("M{} {} L{} {}", n(cx - px * 3.2), n(cy - py * 3.2), n(cx + px * 3.2), n(cy + py * 3.2));
    format!(
        "<g{class}><path d=\"{d}\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"4.2\" stroke-linecap=\"round\"/><path d=\"{d}\" fill=\"none\" stroke=\"{GLOVE}\" stroke-width=\"2.4\" stroke-linecap=\"round\"/><circle cx=\"{}\" cy=\"{}\" r=\"1.9\" fill=\"{GLOVE}\" stroke=\"{INK}\" stroke-width=\"1.1\"/><circle cx=\"{}\" cy=\"{}\" r=\"{MITTEN_R}\" fill=\"{GLOVE}\" stroke=\"{INK}\" stroke-width=\"1.2\"/><path d=\"{cuff}\" stroke=\"{INK}\" stroke-width=\"3.8\" stroke-linecap=\"round\"/><path d=\"{cuff}\" stroke=\"{CREAM}\" stroke-width=\"2\" stroke-linecap=\"round\"/></g>",
        n(tx),
        n(ty),
        n(mx),
        n(my)
    )
}

/// Where every face goes: the side of the bottom tier, inside [`FACE_ZONE`].
const FACE: Face = Face { x: 60.0, y: 82.0, gap: 14.0, r: 6.5, drop: 10.5 };

/// Two little feet over the edge of the plate.
fn feet(kind: &str) -> String {
    let mut s = String::new();
    for x in [38.0, 82.0] {
        s += &match kind {
            "boots" => format!(
                "<path d=\"M{} 102 h9 v7 q4 .5 4 6.5 h-13 Z\" fill=\"{SHOES}\" stroke=\"{INK}\" stroke-width=\"1.4\" stroke-linejoin=\"round\"/>",
                n(x - 6.5)
            ),
            "paws" => format!(
                "<ellipse cx=\"{}\" cy=\"111\" rx=\"7\" ry=\"4.8\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.4\"/><path d=\"M{} 112 v3 M{} 112 v3\" stroke=\"{INK}\" stroke-width=\"1.0\" stroke-linecap=\"round\"/>",
                n(x),
                n(x - 2.2),
                n(x + 2.2)
            ),
            _ => format!(
                "<rect x=\"{}\" y=\"107\" width=\"13\" height=\"8.5\" rx=\"4.2\" fill=\"{SHOES}\" stroke=\"{INK}\" stroke-width=\"1.4\"/><path d=\"M{} 110 h4\" stroke=\"{CREAM}\" stroke-width=\"1.6\" stroke-linecap=\"round\"/>",
                n(x - 6.5),
                n(x - 2.0)
            ),
        };
    }
    s
}

/// What the left hand, at (x, y), holds: thin, and above the hand, so it never crosses the face.
fn prop(kind: &str, x: f64, y: f64) -> String {
    if kind == "none" {
        return String::new();
    }
    let (tx, ty) = (x + 4.0, y - 17.0);
    if kind == "balloon" {
        let top = ty.min(40.0);
        let string = format!("M{} {} Q{} {} 9.5 {}", n(x), n(y), n(x - 3.0), n((y + top) / 2.0), n(top));
        // the string is cream edged with ink, as a stick is, so it shows on a light and a dark page
        return format!(
            "<path d=\"{string}\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"2.6\" stroke-linecap=\"round\"/><path d=\"{string}\" fill=\"none\" stroke=\"{CREAM}\" stroke-width=\"1.2\" stroke-linecap=\"round\"/><ellipse cx=\"9.5\" cy=\"{}\" rx=\"7\" ry=\"8.5\" fill=\"{HOLD}\" stroke=\"{INK}\" stroke-width=\"1.3\"/>",
            n(top - 8.5)
        );
    }
    let stick = format!("M{} {} L{} {}", n(x - 1.0), n(y + 5.0), n(tx), n(ty));
    let head = match kind {
        "spoon" => format!(
            "<ellipse cx=\"{}\" cy=\"{}\" rx=\"4\" ry=\"5.5\" fill=\"var(--accent-honey)\" stroke=\"{INK}\" stroke-width=\"1.3\"/>",
            n(tx),
            n(ty - 3.0)
        ),
        "lollipop" => format!(
            "<circle cx=\"{x}\" cy=\"{y}\" r=\"6\" fill=\"{HOLD}\" stroke=\"{INK}\" stroke-width=\"1.3\"/><path d=\"M{x} {y} q3 -3 0 -4.4 q-4.6 0 -4 5\" fill=\"none\" stroke=\"{CREAM}\" stroke-width=\"1.6\" stroke-linecap=\"round\"/>",
            x = n(tx),
            y = n(ty - 4.0)
        ),
        "wand" => star(tx, ty - 3.0, 6.0, HOLD, 1.2),
        _ => format!(
            "<path d=\"M{} {} l11 4.5 l-9.5 5 Z\" fill=\"{HOLD}\" stroke=\"{INK}\" stroke-width=\"1.3\" stroke-linejoin=\"round\"/>",
            n(tx),
            n(ty)
        ),
    };
    format!(
        "<path d=\"{stick}\" stroke=\"{INK}\" stroke-width=\"2.8\" stroke-linecap=\"round\"/><path d=\"{stick}\" stroke=\"{CREAM}\" stroke-width=\"1.2\" stroke-linecap=\"round\"/>{head}"
    )
}

/// What makes a cake a character: feet, two arms, what one hand holds, a face, what the face
/// wears, and what floats round its mood. Parts come from `look`, pose and expression from `mood`.
fn mascot(look: &Look, base: &Tier, mood: Mood) -> String {
    let (dl, dr) = match mood {
        Mood::Asleep => (9.0, 9.0),
        Mood::Eager => (-17.0, -17.0),
        Mood::Cheeky => (9.0, -18.0),
        Mood::Proud => (-18.0, -18.0),
    };
    let y = base.top + (base.bot - base.top) * 0.6;
    let (left, right) = (CX - base.rx, CX + base.rx);
    // a wide cake reaches out less, so its mittens stay inside the picture
    let reach = (left - MITTEN_R - MITTEN_OUT - 1.0).clamp(1.0, 5.5);
    // an asleep cake's hand hangs down; in the shop's window it still waves, sleepily (ui.css)
    let wave = if mood == Mood::Asleep { " class=\"hand\"" } else { " class=\"wave\"" };
    let mut s = layer("feet", look.feet, &feet(look.feet));
    let (hx, hy) = hand(left, y, -reach, dl);
    s += &layer("props", look.prop, &prop(look.prop, hx, hy));
    s += &layer("arms", look.gloves, &(arm(left, y, -reach, dl, "") + &arm(right, y, reach, dr, wave)));
    s += &layer("face", mood.name(), &face(&FACE, mood, look.accessory));
    let floats: String = match mood {
        Mood::Asleep => [(88.0, 34.0, 5.0), (97.0, 23.0, 6.5), (108.0, 9.0, 8.0)]
            .iter()
            .map(|(x, y, k)| edged(&format!("M{} {} h{k} l-{k} {k} h{k}", n(*x), n(*y)), 1.6))
            .collect(),
        Mood::Proud if !look.epic => [(106.0, 26.0, 4.6), (24.0, 16.0, 2.8), (14.0, 30.0, 4.0)]
            .iter()
            // the third would sit where the left hand's prop is
            .take(if look.prop == "none" { 3 } else { 2 })
            .map(|(x, y, r)| heart(*x, *y, *r, "var(--accent-berry)"))
            .collect(),
        _ => String::new(),
    };
    s + &layer("mood", mood.name(), &floats)
}

/// A cake with `look`, sliced as `slices` says: every served slice is a piece gone from the top
/// tier (at most seven tenths of it, so there is always cake left), and the planned ones are
/// scored on the icing. No slices at all is a whole, unscored cake. `class` is the drawing's CSS
/// class.
pub fn cake_svg(slices: &[SliceState], look: &Look, class: &str) -> String {
    let mood = mood(slices);
    let mut s = format!(
        "<svg class=\"{class}\" viewBox=\"0 0 120 120\"{} data-mood=\"{}\" aria-hidden=\"true\" focusable=\"false\">",
        look.data(),
        mood.name()
    );
    if look.epic {
        let sparkles: String = [(9.0, 26.0, 6.0), (110.0, 16.0, 5.0), (108.0, 50.0, 6.0), (96.0, 34.0, 3.5)]
            .iter()
            .map(|(x, y, r)| sparkle(*x, *y, *r))
            .collect();
        s += &layer("sparkles", "day", &sparkles);
    }
    s += &layer("plate", look.plate, &plate(look.plate));
    let all = tiers(look.shape, look.tiers);
    let last = all.len() - 1;
    let icing = |t: &Tier| {
        format!(
            "<ellipse cx=\"{CX}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" fill=\"{ICING}\" stroke=\"{INK}\" stroke-width=\"1.7\"/>",
            n(t.top),
            n(t.rx),
            n(t.ry)
        )
    };
    // the tiers under the top one: whole
    for (i, t) in all.iter().enumerate().take(last) {
        s += &side(t, 0.0, PI, look, i);
        s += &layer("frosting", look.frosting, &icing(t));
        s += &layer("drip", look.drip, &drips(t, 0.0, PI, look.drip));
        if i > 0 {
            s += &layer("piping", look.piping, &piping(t, 0.0, PI, look.piping));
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
        s += &side(t, 0.0, PI, look, last);
        s += &layer("frosting", look.frosting, &icing(t));
        s += &layer("drip", look.drip, &drips(t, 0.0, PI, look.drip));
        s += &layer("piping", look.piping, &piping(t, 0.0, PI, look.piping));
    } else {
        // the two cut faces, the one further back first, then what is left of the front
        let mut faces = [a0, a1];
        if a0.sin() > a1.sin() {
            faces.swap(0, 1);
        }
        let faces: String = faces.iter().map(|a| cut_face(t, *a)).collect();
        s += &layer("cut", "rainbow", &faces);
        let left = [(0.0, a0.min(PI)), (a1.max(0.0), PI)];
        for (from, to) in left {
            s += &side(t, from, to, look, last);
        }
        let (x0, y0) = rim(t, a0, 0.0);
        let (x1, y1) = rim(t, a1, 0.0);
        let large = if 2.0 * PI - 2.0 * half > PI { 1 } else { 0 };
        let top = format!(
            "<path d=\"M{CX} {} L{} {} A{} {} 0 {large} 1 {} {} Z\" fill=\"{ICING}\" stroke=\"{INK}\" stroke-width=\"1.7\" stroke-linejoin=\"round\"/>",
            n(t.top),
            n(x1),
            n(y1),
            n(t.rx),
            n(t.ry),
            n(x0),
            n(y0)
        );
        s += &layer("frosting", look.frosting, &top);
        for (from, to) in left {
            s += &layer("drip", look.drip, &drips(t, from, to, look.drip));
            s += &layer("piping", look.piping, &piping(t, from, to, look.piping));
        }
    }
    // the slices still in the cake: scored on the icing, a dashed line between each two
    let planned = (total - served).min(SCORES_MAX);
    if planned > 1 {
        let left = 2.0 * PI - 2.0 * half;
        let cuts = if half == 0.0 { planned } else { planned - 1 };
        let mut lines = String::new();
        for k in 0..cuts {
            let a = if half == 0.0 {
                left * (k as f64) / (planned as f64) - PI / 2.0
            } else {
                a1 + left * ((k + 1) as f64) / (planned as f64)
            };
            let (x, y) = rim(t, a, 0.0);
            lines += &format!(
                "<path class=\"score\" d=\"M{CX} {} L{} {}\" stroke=\"{INK}\" stroke-width=\"1.1\" stroke-dasharray=\"3 2.5\" stroke-linecap=\"round\"/>",
                n(t.top),
                n(x),
                n(y)
            );
        }
        s += &layer("scores", "dashes", &lines);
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
            p += &side(t, f0, f1, look, last);
            p += &format!(
                "<path d=\"M{CX} {} L{} {} A{} {} 0 0 1 {} {} Z\" fill=\"{ICING}\" stroke=\"{INK}\" stroke-width=\"1.7\" stroke-linejoin=\"round\"/>",
                n(t.top),
                n(x0),
                n(y0),
                n(t.rx),
                n(t.ry),
                n(x1),
                n(y1)
            );
            p += &drips(t, f0, f1, look.drip);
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
    s += &layer("topper", look.topper, &topping(look.topper, y));
    s += &mascot(look, &all[0], mood);
    s + "</svg>"
}

/// What the cake stands on.
fn plate(kind: &str) -> String {
    const DISH: &str = "ellipse cx=\"60\" cy=\"96\" rx=\"57\" ry=\"15\"";
    const LEG: &str = "path d=\"M50 100 L43 117 H77 L70 100 Z\"";
    let dish = format!("<{DISH} fill=\"{PLATE}\" stroke=\"{INK}\" stroke-width=\"1.7\"/>");
    // every rim is under every shape, so none cuts into a neighbour
    let under = cream_rim(DISH, 4.5);
    match kind {
        "stand" => format!(
            "{under}{}<{LEG} fill=\"{PLATE}\" stroke=\"{INK}\" stroke-width=\"1.7\" stroke-linejoin=\"round\"/>{dish}",
            cream_rim(LEG, 4.5)
        ),
        "doily" => {
            let lace: Vec<String> = (0..=12)
                .map(|k| {
                    let a = PI * f64::from(k) / 12.0;
                    format!(
                        "circle cx=\"{}\" cy=\"{}\" r=\"4.6\"",
                        n(CX + 53.0 * a.cos()),
                        n(96.0 + 14.0 * a.sin())
                    )
                })
                .collect();
            let rims: String = lace.iter().map(|c| cream_rim(c, 3.2)).collect();
            let holes: String = lace
                .iter()
                .map(|c| format!("<{c} fill=\"var(--doily)\" stroke=\"{INK}\" stroke-width=\"1.2\"/>"))
                .collect();
            under + &rims + &holes + &dish
        }
        _ => under + &dish,
    }
}

/// One slice of the cake with `look`, cut and seen from the side with its rainbow inside. It is a
/// piece of that cake's own top tier: as long as the tier is wide and as tall as its side, in the
/// tier's sponge at the rim with the cake's drip, sprinkles and a token of its topper on the icing,
/// so a slice is known for its cake's. A served slice is on a plate with a fork beside it; a
/// planned one has a dashed outline and no plate, because it has not left the cake.
pub fn slice_svg(state: SliceState, look: &Look) -> String {
    let all = tiers(look.shape, look.tiers);
    let last = all.len() - 1;
    let t = &all[last];
    // the wedge, in the slice's own frame: from the middle of the cake at the left (x 6) out to the
    // rim, standing on its foot (45 at the middle, 41 at the rim)
    let len = (30.0 + t.rx * 0.5).clamp(38.0, 50.0);
    let tall = (12.0 + (t.bot - t.top) * 0.45).clamp(18.0, 26.0);
    let rim_x = 6.0 + len;
    let (back, front) = (41.0 - tall, 48.0 - tall);
    let apex = (6.0 + len * 0.625, back - 9.0);
    // the face and its parts move with the middle of the cut face, and shrink with a short one
    let fx = |x: f64| 6.0 + (x - 6.0) * len / 48.0;
    let dy = 12.0 - tall / 2.0;
    let k = (tall / 24.0).clamp(0.85, 1.0);
    let mut s = format!(
        "<svg class=\"slice-art\" viewBox=\"0 0 72 56\"{} aria-hidden=\"true\" focusable=\"false\">",
        look.data()
    );
    let dash = if state == SliceState::Served { "" } else { " stroke-dasharray=\"3.5 2.5\"" };
    if state == SliceState::Served {
        // a little inside the picture's edge, so the rim is whole; rim and dish are one group,
        // which the page squashes as the slice lands
        const DISH: &str = "ellipse cx=\"31\" cy=\"47\" rx=\"28.5\" ry=\"6.5\"";
        s += "<g class=\"plate\">";
        s += &cream_rim(DISH, 4.2);
        s += &format!("<{DISH} fill=\"{PLATE}\" stroke=\"{INK}\" stroke-width=\"1.7\"/>");
        s += "</g>";
        // the fork: drawn twice, a cream edge under the ink, so it shows on the dark page too
        s += "<g class=\"fork\">";
        for (colour, width) in [(CREAM, "4"), (INK, "1.6")] {
            s += &format!(
                "<path d=\"M66 22 V50 M62.5 10 V19 Q62.5 22 66 22 Q69.5 22 69.5 19 V10 M66 10 V19\" fill=\"none\" stroke=\"{colour}\" stroke-width=\"{width}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>"
            );
        }
        s += "</g>";
    }
    // the slice itself, as one group: the page drops a served one onto its plate
    s += "<g class=\"wedge\">";
    // the rim: a sliver of the top tier's own sponge, with its drip over the top
    s += &format!(
        "<path d=\"M{rx} {} L{} {} V{} L{rx} 41 Z\" fill=\"{}\" stroke=\"{INK}\" stroke-width=\"1.2\" stroke-linejoin=\"round\"{dash}/>",
        n(back),
        n(rim_x + 4.0),
        n(back + 2.0),
        n(42.5),
        SPONGE[last],
        rx = n(rim_x)
    );
    let hang = match look.drip {
        "drops" => [5.5, 2.5, 5.5],
        "ruffle" => [3.5, 3.5, 3.5],
        _ => [4.5, 4.5, 4.5],
    };
    s += &format!(
        "<path d=\"M{} {} L{} {} Q{} {} {} {} Q{} {} {} {} Q{} {} {} {} Z\" fill=\"{DRIP}\" stroke=\"{INK}\" stroke-width=\"1.2\" stroke-linejoin=\"round\"/>",
        n(rim_x - 1.0),
        n(back),
        n(rim_x + 4.0),
        n(back + 2.0),
        n(rim_x + 3.6),
        n(back + 2.0 + hang[0] * 2.0),
        n(rim_x + 2.6),
        n(back + 1.6),
        n(rim_x + 1.8),
        n(back + 1.2 + hang[1] * 2.0),
        n(rim_x + 1.0),
        n(back + 0.8),
        n(rim_x),
        n(back + 0.8 + hang[2] * 2.0),
        n(rim_x - 1.0),
        n(back)
    );
    // the cut face: six layers between the top edge and the foot
    let bands = RAINBOW.len() as f64;
    for (j, colour) in RAINBOW.iter().enumerate() {
        let (f0, f1) = ((j as f64) / bands, ((j + 1) as f64) / bands);
        s += &format!(
            "<path class=\"layer\" d=\"M6 {} L{rx} {} L{rx} {} L6 {} Z\" fill=\"{colour}\"/>",
            n(front + (45.0 - front) * f0),
            n(back + (41.0 - back) * f0),
            n(back + (41.0 - back) * f1),
            n(front + (45.0 - front) * f1),
            rx = n(rim_x)
        );
    }
    s += &format!(
        "<path d=\"M6 {} L{rx} {} V41 L6 45 Z\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"1.7\" stroke-linejoin=\"round\"{dash}/>",
        n(front),
        n(back),
        rx = n(rim_x)
    );
    // the icing on top, the cake's own frosting, with its sprinkles and a token of its topper
    s += &format!(
        "<path d=\"M6 {} L{} {} L{} {} Z\" fill=\"{ICING}\" stroke=\"{INK}\" stroke-width=\"1.7\" stroke-linejoin=\"round\"{dash}/>",
        n(front),
        n(apex.0),
        n(apex.1),
        n(rim_x),
        n(back)
    );
    if look.sprinkles != "none" {
        for (j, (fa, fb)) in [(0.3, 0.5), (0.55, 0.3), (0.7, 0.62)].iter().enumerate() {
            // a point on the icing: part way from the tip towards the apex, then towards the rim
            let (ax, ay) = (6.0 + (apex.0 - 6.0) * fa, front + (apex.1 - front) * fa);
            let (x, y) = (ax + (rim_x - ax) * fb * 0.5, ay + (back - ay) * fb * 0.5);
            let fill = SPRINKLE[(j * 2) % 5];
            s += &match look.sprinkles {
                "capsules" => format!(
                    "<path d=\"M{} {} L{} {}\" stroke=\"{fill}\" stroke-width=\"1.8\" stroke-linecap=\"round\"/>",
                    n(x - 1.4),
                    n(y - 0.6),
                    n(x + 1.4),
                    n(y + 0.6)
                ),
                "pearls" => format!("<circle cx=\"{}\" cy=\"{}\" r=\"1.3\" fill=\"{fill}\" stroke=\"{INK}\" stroke-width=\"0.7\"/>", n(x), n(y)),
                _ => star(x, y, 2.4, fill, 0.7),
            };
        }
    }
    let (tx, ty) = (6.0 + (apex.0 - 6.0) * 0.95 + (rim_x - apex.0) * 0.1, apex.1 + 5.5);
    s += &match look.topper {
        "star" => star(tx, ty - 1.0, 3.8, TRIM, 1.1),
        "heart" => heart(tx, ty - 2.0, 2.2, TRIM),
        _ => {
            let fill = match look.topper {
                "cherry" | "strawberry" => "var(--accent-cherry)",
                "candles" => "var(--accent-honey)",
                "rainbow" => "var(--accent-sky)",
                "crown" => "var(--crown)",
                _ => TRIM,
            };
            format!("<circle cx=\"{}\" cy=\"{}\" r=\"2.8\" fill=\"{fill}\" stroke=\"{INK}\" stroke-width=\"1.1\"/>", n(tx), n(ty))
        }
    };
    // the face, in the slice's own group so it lands with it: a served slice beams and holds its
    // fork; a planned one peeks out and waits
    s += &format!(
        "<circle cx=\"{}\" cy=\"{}\" r=\"2\" fill=\"var(--cheek)\" stroke=\"{CREAM}\" stroke-width=\"0.8\"/><circle cx=\"{}\" cy=\"{}\" r=\"2\" fill=\"var(--cheek)\" stroke=\"{CREAM}\" stroke-width=\"0.8\"/>",
        n(fx(18.5)),
        n(34.5 + dy),
        n(fx(43.0)),
        n(31.5 + dy)
    );
    match state {
        SliceState::Served => {
            s += &format!("<g class=\"eyes\">{}{}</g>", eye(fx(23.0), 29.0 + dy, 4.2 * k), eye(fx(38.0), 27.0 + dy, 4.2 * k));
            s += &grin(fx(31.0), 33.5 + dy, 3.8 * k);
            let (y, reach) = (33.0 + dy, 66.0 - MITTEN_OUT - rim_x - 4.0);
            s += &arm(rim_x + 4.0, y, reach, 2.5, "");
        }
        SliceState::Planned => {
            s += &format!("<g class=\"eyes\">{}{}</g>", eye(fx(23.0), 28.0 + dy, 4.0 * k), eye(fx(38.0), 26.0 + dy, 4.0 * k));
            s += &format!(
                "<circle cx=\"{}\" cy=\"{}\" r=\"1.9\" fill=\"{INK}\" stroke=\"{CREAM}\" stroke-width=\"1\"/>",
                n(fx(31.0)),
                n(36.0 + dy)
            );
        }
    }
    s + "</g></svg>"
}

/// A baker: a round face under a chef's hat, its colour from a hash of the baker's name.
pub fn baker_svg(name: &str) -> String {
    const FACES: [&str; 6] = [
        "var(--sponge-lemon)",
        "var(--sponge-honey)",
        "var(--sponge-berry)",
        "var(--sponge-grape)",
        "var(--sponge-sky)",
        "var(--sponge-mint)",
    ];
    let h = hash(name);
    let face = FACES[(h % 6) as usize];
    let cheeks = if (h >> 8) % 2 == 0 { "var(--cheek)" } else { "var(--cheek-red)" };
    format!(
        "<svg class=\"baker-art\" viewBox=\"0 0 32 32\" aria-hidden=\"true\" focusable=\"false\"><circle cx=\"16\" cy=\"21\" r=\"9\" fill=\"{face}\" stroke=\"{INK}\" stroke-width=\"1.4\"/><path d=\"M9 13 Q5 12 6 8 Q7 4 11 5 Q13 1 17 2.5 Q21 1 22.5 5 Q27 4.5 26.5 9 Q26.5 12.5 23 13 Z\" fill=\"{CREAM}\" stroke=\"{INK}\" stroke-width=\"1.4\" stroke-linejoin=\"round\"/><g class=\"eyes\"><circle cx=\"12.6\" cy=\"20\" r=\"1.9\" fill=\"{INK}\"/><circle cx=\"19.4\" cy=\"20\" r=\"1.9\" fill=\"{INK}\"/><circle cx=\"12.2\" cy=\"19.4\" r=\"0.7\" fill=\"{CREAM}\"/><circle cx=\"19\" cy=\"19.4\" r=\"0.7\" fill=\"{CREAM}\"/></g><circle cx=\"10.5\" cy=\"23.5\" r=\"1.6\" fill=\"{cheeks}\"/><circle cx=\"21.5\" cy=\"23.5\" r=\"1.6\" fill=\"{cheeks}\"/><path d=\"M13 24.5 Q16 27.5 19 24.5\" fill=\"none\" stroke=\"{INK}\" stroke-width=\"1.2\" stroke-linecap=\"round\"/></svg>"
    )
}

/// The piped alphabet: each letter's strokes and how far it carries the bag along. Every letter
/// starts and ends at height 22 (the baseline is 26, small letters reach 14), so they join up.
fn piped(c: char) -> Option<(f64, &'static str)> {
    Some(match c {
        'a' => (20.0, "M0 22 L3 21 M13 16 C9 12 3 15 3 21 C3 27 10 27 13 19 L14 14 C13 20 13 26 16 26 C18 26 19 24 20 22"),
        'b' => (18.0, "M0 22 C6 17 10 8 8.5 4.5 C7 2 4.5 8 4.5 16 C4.5 28 14 28 14 19 C14 15 11 15 11.5 18 C12 21 16 21 18 22"),
        'c' => (14.0, "M0 22 L3 21 M12 16.5 C10 12 3 14 3 20.5 C3 27 10 28 14 22"),
        'd' => (20.0, "M0 22 L3 21 M13 16 C9 12 3 15 3 21 C3 27 10 27 13 19 L15 4 C14 14 13 26 16.5 26 C18.5 26 19 24 20 22"),
        'e' => (14.0, "M0 22 C5 22 10 19 9 15.5 C8 12.5 3 14 3 20 C3 27 10 28 14 22"),
        'f' => (14.0, "M0 22 C7 17 12 8 10 4.5 C8 2 6 8 6 14 L5 34 C5 38 9 36 8 32 C8 28 6 25 6 25 C10 26 12 24 14 22"),
        'g' => (19.0, "M0 22 L3 21 M13 16 C9 12 3 15 3 21 C3 27 10 27 13 19 L14 14 L13 32 C13 38 4 37 5 32 C6 29 14 26 19 22"),
        'h' => (18.0, "M0 22 C6 17 11 8 9 4.5 C7 2 5 8 4.5 14 L4 26 C5 19 8 14 11 14 C14 14 12.5 20 12.5 23 C12.5 27 16 26 18 22"),
        'i' => (11.0, "M0 22 C2 20 4 16 4.5 14 C4 20 4 26 7 26 C9 26 10 24 11 22 M5.5 7 L5.6 7"),
        'j' => (11.0, "M0 22 C2 20 4 16 5 14 L4 32 C3 37 -4 36 -3 32 C-2 29 6 26 11 22 M6 7 L6.1 7"),
        'k' => (17.0, "M0 22 C6 17 10 8 8.5 4.5 C7 2 5 8 4.5 14 L4 26 M13 14 C11 18 8 19 5 20 C9 20 10 26 13 26 C15 26 16 24 17 22"),
        'l' => (12.0, "M0 22 C6 17 10 8 8.5 4.5 C7 2 5 8 5 16 C5 24 6 26 8 26 C10 26 11 24 12 22"),
        'm' => (24.0, "M0 22 C2 20 3 14 4 14 C6 14 5 20 5 26 C5 19 8 14 10.5 14 C13 14 12 20 12 26 C12 19 15 14 17.5 14 C20 14 19 20 19 23 C19 27 22 26 24 22"),
        'n' => (17.0, "M0 22 C2 20 3 14 4 14 C6 14 5 20 5 26 C5 19 8 14 10.5 14 C13 14 12 20 12 23 C12 27 15 26 17 22"),
        'o' => (18.0, "M0 22 L3 21 M9 14 C4 13 2.5 18 3 21 C4 28 14 27 14 19 C14 14 10 13 9 14 C9 18 14 19 18 22"),
        'p' => (19.0, "M0 22 C2 20 4 15 5 13 L4 36 M4.5 20 C6 13 14 12 14.5 19 C15 26 8 28 4.5 24.5 M13 24 C15 26 17 25 19 22"),
        'q' => (19.0, "M0 22 L3 21 M13 16 C9 12 3 15 3 21 C3 27 10 27 13 19 L14 14 L13 36 C15 36 17 30 17 28 M13 25 C16 26 18 24 19 22"),
        'r' => (16.0, "M0 22 C2 20 3 14 4.5 13 C5 16 9 16 12 14.5 C10 18 9 26 12 26 C14 26 15 24 16 22"),
        's' => (16.0, "M0 22 C4 20 7 16 8 13 C8 17 13 20 12 23.5 C11 27 6 27 4 24.5 M12 24 C14 24 15 23 16 22"),
        't' => (14.0, "M0 22 C4 18 7 10 8 5 C7 14 6 26 10 26 C12 26 13 24 14 22 M3 12.5 L13 11.5"),
        'u' => (20.0, "M0 22 C2 20 4 16 4.5 14 C4 20 4 26 7.5 26 C11 26 13 20 13.5 14 C13 20 13 26 16 26 C18 26 19 24 20 22"),
        'v' => (18.0, "M0 22 C2 18 3 14 5 14 C7 14 6 26 9 26 C13 26 14 19 13.5 14 C14 18 16 20 18 22"),
        'w' => (24.0, "M0 22 C2 20 4 16 4.5 14 C4 20 4 26 7.5 26 C11 26 12 20 12 15 C12 20 12 26 15.5 26 C19 26 20 19 19.5 14 C20 18 22 20 24 22"),
        'x' => (16.0, "M0 22 C2 17 4 14 6 15 C9 17 9 26 12 26 C14 26 15 24 16 22 M13 14 L4 26"),
        'y' => (19.0, "M0 22 C2 20 4 16 4.5 14 C4 20 4 26 7.5 26 C11 26 13 20 13.5 14 L12.5 32 C12 38 3 37 4 32 C5 29 14 26 19 22"),
        'z' => (16.0, "M0 22 C2 18 4 14 7 14 C11 14 11 19 6 21 C12 20 13 26 10 31 C8 36 3 36 4 32 C5 28 12 26 16 22"),
        '0' => (17.0, "M8.5 6 C2 6 2 26 8.5 26 C15 26 15 6 8.5 6 Z"),
        '1' => (12.0, "M3 10 L7.5 6 V26"),
        '2' => (17.0, "M3 11 C4 4 14 5 13 12 C12.5 16 6 21 3 26 H14"),
        '3' => (17.0, "M3 9 C6 4 14 6 13 11 C12.5 14.5 9 15 7 15 C11 15 14.5 17 14 21 C13 27 5 27 2.5 23"),
        '4' => (17.0, "M11 26 V6 L2.5 20 H15"),
        '5' => (17.0, "M13.5 6 H5 L4 15 C8 12 14.5 14 14 20 C13.5 27 5 27 2.5 23"),
        '6' => (17.0, "M12 6 C6 8 3 14 3 20 C3 28 14 28 14 20 C14 13 5 13 3.5 19"),
        '7' => (16.0, "M2.5 6 H14 C10 12 7 19 6.5 26"),
        '8' => (17.0, "M8.5 15 C2 12 4 6 8.5 6 C13 6 15 12 8.5 15 C1 18 2 26 8.5 26 C15 26 16 18 8.5 15 Z"),
        '9' => (17.0, "M13.5 12 C12 19 3 18 3 12 C3 4 14 4 14 12 C14 19 11 24 6 26"),
        '-' => (14.0, "M3 19 H11"),
        _ => return None,
    })
}

/// The most letters that fit a painted sign: a longer name is set in plain type.
const SIGN_MAX: usize = 20;

/// `name` piped in icing on a bakehouse sign: a board with icing dripping over its top edge. It is
/// a drawing, so the page keeps the name beside it as text for a screen reader. `None` for a name
/// with a character the piping bag has no letter for, or too long for a sign.
pub fn lettering_svg(name: &str) -> Option<String> {
    let letters: Vec<(f64, &str)> = name.chars().map(piped).collect::<Option<_>>()?;
    if letters.is_empty() || letters.len() > SIGN_MAX {
        return None;
    }
    let wide: f64 = letters.iter().map(|l| l.0).sum();
    let w = wide + 28.0;
    let mut s = format!(
        "<svg class=\"lettering\" viewBox=\"0 0 {w0} 50\" aria-hidden=\"true\" focusable=\"false\"><rect x=\"0.5\" y=\"0.5\" width=\"{}\" height=\"49\" rx=\"11\" fill=\"{CREAM}\"/><rect x=\"3\" y=\"3\" width=\"{}\" height=\"44\" rx=\"9\" fill=\"var(--sign-board)\" stroke=\"{INK}\" stroke-width=\"2.5\"/>",
        n(w - 1.0),
        n(w - 6.0),
        w0 = n(w)
    );
    // the icing: drips of three lengths, left to right
    let drips = (w / 16.0).round().max(2.0);
    let step = (w - 8.5) / drips;
    let mut d = format!("M4.2 11 V10 Q4.2 4.2 10 4.2 H{} Q{x} 4.2 {x} 10 V11", n(w - 10.0), x = n(w - 4.2));
    for k in 0..drips as usize {
        let deep = [5.0, 2.0, 3.5][k % 3];
        d += &format!(" q{} {} {} 0", n(-step / 2.0), n(deep * 2.0), n(-step));
    }
    s += &format!("<path d=\"{d} Z\" fill=\"var(--sign-icing)\" stroke=\"{INK}\" stroke-width=\"1.5\" stroke-linejoin=\"round\"/>");
    for (colour, width) in [(INK, "8"), (CREAM, "3.8")] {
        s += &format!("<g fill=\"none\" stroke=\"{colour}\" stroke-width=\"{width}\" stroke-linecap=\"round\" stroke-linejoin=\"round\">");
        let mut x = 14.0;
        for (adv, d) in &letters {
            s += &format!("<path transform=\"translate({} 7.5)\" d=\"{d}\"/>", n(x));
            x += adv;
        }
        s += "</g>";
    }
    Some(s + "</svg>")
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
    fn every_mood_has_its_own_face_and_its_own_words() {
        for look in [Look::of("o/r"), Look::of("bdelanghe/cake"), Look::epic("o/r")] {
            let (mut words, mut drawn): (Vec<String>, Vec<String>) = (vec![], vec![]);
            for (served, planned) in [(0, 0), (0, 4), (2, 2), (4, 0)] {
                let mut slices = vec![SliceState::Served; served];
                slices.extend(vec![SliceState::Planned; planned]);
                let told = cake_told(&slices, &look);
                assert!(!words.contains(&told), "{told}");
                words.push(told);
                let svg = cake_svg(&slices, &look, "cake-art");
                assert_eq!(svg.matches("class=\"eyes\"").count(), 1, "{svg}");
                let face = svg.split("class=\"eyes\"").nth(1).unwrap_or_default().to_string();
                assert!(!drawn.contains(&face), "{face}");
                drawn.push(face);
            }
        }
    }

    #[test]
    fn a_name_is_piped_on_a_sign_or_left_to_plain_type() {
        for name in ["o", "oven", "abcdefghijklmnopqrst", "uvwxyz-0123456789"] {
            let svg = lettering_svg(name).expect(name);
            assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"), "{svg}");
            assert!(svg.contains("aria-hidden=\"true\"") && !svg.contains("<text"), "{svg}");
            assert_eq!(svg.matches("transform=").count(), name.len() * 2, "{svg}");
        }
        for name in ["", "Ünï", "a_b", "a<b", "abcdefghijklmnopqrstu"] {
            assert_eq!(lettering_svg(name), None, "{name}");
        }
    }

    #[test]
    fn the_cake_of_the_day_is_the_same_cake_with_a_crown_and_sparkles() {
        let (look, day) = (Look::of("o/r"), Look::epic("o/r"));
        let (plain, epic) = (cake(0, 1, &look), cake(0, 1, &day));
        assert_eq!(plain.matches("class=\"sparkle\"").count(), 0, "{plain}");
        assert_eq!(epic.matches("class=\"sparkle\"").count(), 4, "{epic}");
        assert!(epic.contains("M49 ") && !plain.contains("M49 "), "the crown: {epic}");
        assert_eq!(
            (day.plate, day.feet, day.tiers, day.sponge, day.pattern, day.filling, day.frosting),
            (look.plate, look.feet, look.tiers, look.sponge, look.pattern, look.filling, look.frosting)
        );
        assert_eq!(
            (day.drip, day.piping, day.sprinkles, day.accessory, day.gloves),
            (look.drip, look.piping, look.sprinkles, look.accessory, look.gloves)
        );
    }

    /// Made-up names, enough of them to meet every part.
    fn many() -> impl Iterator<Item = String> {
        (0..5000).map(|i| format!("bakery-{}/cake-{i}", i % 37))
    }

    #[test]
    fn every_generated_cake_keeps_the_rules() {
        use std::collections::HashSet;
        let mut met: [HashSet<&str>; 16] = Default::default();
        for name in many() {
            let look = Look::of(&name);
            assert!((2..=3).contains(&look.tiers), "{name}: {} tiers", look.tiers);
            let [a, b, c] = look.sponge;
            assert!(a != b && b != c && a != c, "{name}: {:?}", look.sponge);
            assert!(!look.sponge.contains(&look.frosting), "{name}: frosting is a sponge");
            assert!(!look.sponge.contains(&look.filling), "{name}: filling is a sponge");
            if BIG_TOPPERS.contains(&look.topper) {
                assert_eq!(look.prop, "none", "{name}: a big topper and a prop");
            }
            let parts = [
                look.plate, look.feet, look.pattern, look.filling, look.frosting, look.drip,
                look.piping, look.sprinkles, look.topper, look.accessory, look.gloves, look.prop,
                look.trim, look.hold, look.shoes, look.shape,
            ];
            for (seen, part) in met.iter_mut().zip(parts) {
                seen.insert(part);
            }
        }
        let lists: [&[&str]; 16] = [
            &PLATES, &FEET, &PATTERNS, &FILLINGS, &FROSTINGS, &DRIPS, &PIPINGS, &SPRINKLINGS,
            &TOPPERS, &ACCESSORIES, &GLOVES, &PROPS, &ACCENTS, &ACCENTS, &ACCENTS, &SHAPES,
        ];
        for (seen, list) in met.iter().zip(lists) {
            assert_eq!(seen.len(), list.len(), "parts never drawn: {list:?} met {seen:?}");
        }
    }

    #[test]
    fn every_listed_layer_is_the_one_a_cake_rolls() {
        for name in many().take(500) {
            let look = Look::of(&name);
            for l in &LAYERS {
                let part = look.part(l.name).unwrap_or_else(|| panic!("{}: no such layer", l.name));
                let rolled = l.parts[roll(&name, l.name, l.parts.len())];
                assert!(l.parts.contains(&part), "{name}: {} {part}", l.name);
                // a layer with no clash is its own roll, always; one with a clash only steps on
                if l.clash.is_empty() {
                    assert_eq!(part, rolled, "{name}: {}", l.name);
                } else if l.name == "prop" {
                    assert!(part == rolled || (part == "none" && BIG_TOPPERS.contains(&look.topper)), "{name}: {part}");
                } else {
                    let others: Vec<&str> = ["sponge-1", "sponge-2", "sponge-3"]
                        .into_iter()
                        .filter(|s| *s != l.name)
                        .filter_map(|s| look.part(s))
                        .collect();
                    assert!(part == rolled || others.contains(&rolled), "{name}: {} {part}, rolled {rolled}", l.name);
                }
            }
            // every part the svg says is one of the listed ones, and nothing is left off the list
            assert_eq!(look.data().matches("data-").count(), 14, "{name}");
        }
        let said = LAYERS.iter().find(|l| l.name == "prop").map(|l| l.clash).unwrap_or_default();
        for big in BIG_TOPPERS {
            assert!(said.contains(big), "the prop's clash does not name {big}");
        }
    }

    #[test]
    fn a_shown_part_is_drawn_and_the_cake_round_it_keeps_the_rules() {
        for l in &LAYERS {
            for part in l.parts {
                for name in ["bakery/one", "bakery/two", "bakery/three", "bakery/four"] {
                    let look = Look::of(name).showing(l.name, part).unwrap_or_else(|| panic!("{} {part}", l.name));
                    assert_eq!(look.part(l.name), Some(*part), "{name}: {} {part}", l.name);
                    let [a, b, c] = look.sponge;
                    assert!(a != b && b != c && a != c, "{name}: {} {part}: {:?}", l.name, look.sponge);
                    assert!(!look.sponge.contains(&look.frosting) && !look.sponge.contains(&look.filling), "{name}: {} {part}", l.name);
                    assert!(!BIG_TOPPERS.contains(&look.topper) || look.prop == "none", "{name}: {} {part}", l.name);
                }
            }
        }
        assert!(Look::of("bakery/one").showing("plate", "no such part").is_none());
        assert!(Look::of("bakery/one").showing("no such layer", "plate").is_none());
    }

    #[test]
    fn the_listed_moods_are_the_ones_a_cake_has() {
        let drawn = [cake(0, 0, &Look::of("a/b")), cake(0, 3, &Look::of("a/b")), cake(1, 2, &Look::of("a/b")), cake(3, 0, &Look::of("a/b"))];
        for ((mood, ..), svg) in MOODS.iter().zip(drawn) {
            assert!(svg.contains(&format!("data-mood=\"{mood}\"")), "{mood}");
        }
    }

    #[test]
    fn a_layer_rolls_on_its_own() {
        // a layer's choice is a roll of its own stream: what another layer rolls tells nothing of
        // it, so a part added to one list leaves every other layer as it was
        for (one, two) in [("plate", "feet"), ("topper", "accessory"), ("drip", "piping")] {
            let mut pairs = [[0; 3]; 3];
            for name in many() {
                pairs[roll(&name, one, 3)][roll(&name, two, 3)] += 1;
            }
            for n in pairs.iter().flatten() {
                assert!((400..720).contains(n), "{one} and {two} move together: {pairs:?}");
            }
        }
        // the recipe is versioned: these change only with a new RECIPE
        assert_eq!(RECIPE, "cake-v1");
    }

    /// The token `ui.css` gives a colour part, such as `sponge` `lemon`.
    fn token_of(layer: &str, part: &str) -> String {
        let css = include_str!("../ui.css");
        let rule = format!("svg[data-{layer}=\"{part}\"]{{--c-{layer}:var(--");
        let at = css.find(&rule).unwrap_or_else(|| panic!("ui.css has no rule {rule}"));
        css[at + rule.len()..].split(')').next().unwrap_or_default().to_string()
    }

    /// The relative luminance of a token's colour (WCAG), read from the generated tokens.
    fn luminance(token: &str) -> f64 {
        let css = include_str!("../../../../design/tokens.css");
        let at = css.find(&format!("--{token}:#")).unwrap_or_else(|| panic!("no token {token}"));
        let hex = css[at..].split('#').nth(1).unwrap_or_default();
        let part = |i: usize| {
            let c = f64::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or_default()) / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * part(0) + 0.7152 * part(2) + 0.0722 * part(4)
    }

    #[test]
    fn every_colour_part_has_a_rule_and_the_ink_shows_on_it() {
        let ink = luminance("on-layer");
        let lists: [(&str, &[&str]); 9] = [
            ("trim", &ACCENTS),
            ("hold", &ACCENTS),
            ("shoes", &ACCENTS),
            ("sponge", &FLAVOURS),
            ("sponge-2", &FLAVOURS),
            ("sponge-3", &FLAVOURS),
            ("filling", &FILLINGS),
            ("frosting", &FROSTINGS),
            ("gloves", &GLOVES),
        ];
        for (layer, list) in lists {
            for part in list {
                let token = token_of(layer, part);
                // the hash picks a word, and the word is the end of the token's own name
                assert!(token.ends_with(&format!("-{part}")), "{layer} {part} is --{token}");
                let ratio = (luminance(&token) + 0.05) / (ink + 0.05);
                assert!(ratio >= 4.5, "{layer} {part}: ink on --{token} is {ratio:.2}");
            }
        }
        // the drip is the frosting's, so it takes its colour in the frosting's own rule
        for part in FROSTINGS {
            let css = include_str!("../ui.css");
            let drip = format!("--c-drip:var(--drip-{part})");
            assert!(css.contains(&drip), "ui.css has no {drip}");
            let ratio = (luminance(&format!("drip-{part}")) + 0.05) / (ink + 0.05);
            assert!(ratio >= 4.5, "drip {part}: ink on it is {ratio:.2}");
        }
        // the line of filling and the frosting are never the flavour of a sponge they touch
        for name in many() {
            let look = Look::of(&name);
            for (layer, part) in [("filling", look.filling), ("frosting", look.frosting)] {
                assert!(!look.sponge.contains(&part), "{name}: {layer} {part}");
            }
        }
    }

    #[test]
    fn the_candles_and_every_plate_have_a_cream_rim_under_their_ink() {
        for s in [topping("candles", 40.0), plate("plate"), plate("stand"), plate("doily")] {
            let mut inked = 0;
            for (shape, rest) in s.split('<').filter_map(|e| e.split_once(" fill=")) {
                if rest.contains(INK) {
                    inked += 1;
                    let under = s.find(&format!("<{shape} ")).unwrap();
                    assert!(s[under..].starts_with(&format!("<{shape} fill=\"{CREAM}\" stroke=\"{CREAM}\"")), "{shape} in {s}");
                }
            }
            assert!(inked > 0, "{s}");
        }
        let slice = slice_svg(SliceState::Served, &Look::of("a/b"));
        assert!(slice.matches(&format!("fill=\"{CREAM}\" stroke=\"{CREAM}\"")).count() == 1, "{slice}");
    }

    /// The circles of a layer, as (x, y, r).
    fn circles(svg: &str, class: &str) -> Vec<(f64, f64, f64)> {
        let mut found = vec![];
        for part in svg.split(&format!("<g class=\"l-{class}\"")).skip(1) {
            let part = part.split("</g>").next().unwrap_or_default();
            for c in part.split("<circle ").skip(1) {
                let get = |k: &str| -> f64 {
                    c.split(&format!("{k}=\"")).nth(1).unwrap().split('"').next().unwrap().parse().unwrap()
                };
                found.push((get("cx"), get("cy"), get("r")));
            }
        }
        found
    }

    #[test]
    fn the_face_is_whole_on_the_bottom_tier_and_nothing_is_strewn_on_it() {
        let (x0, y0, x1, y1) = FACE_ZONE;
        for shape in SHAPES {
            for count in [2, 3] {
                let all = tiers(shape, count);
                let base = &all[0];
                assert!(y0 > base.top + 4.0 && y1 < base.bot + base.ry, "{shape} {count} tiers");
                assert!(x0 > CX - base.rx && x1 < CX + base.rx, "{shape} {count} tiers");
                // the bottom tier stands on the plate, each tier on the one under it, all inside the picture
                assert_eq!(base.bot, 92.0, "{shape} {count} tiers");
                for w in all.windows(2) {
                    assert!(w[1].rx < w[0].rx && (w[1].bot - w[0].top).abs() <= 1.0, "{shape} {count} tiers");
                }
                let top = &all[all.len() - 1];
                assert!(top.top - top.ry > 10.0 && CX + base.rx < 114.0, "{shape} {count} tiers");
            }
        }
        assert!(FACE.x - FACE.gap - FACE.r > x0 && FACE.x + FACE.gap + FACE.r < x1);
        assert!(FACE.r >= 6.0, "the face has a least size");
        for name in many().take(1500) {
            let look = Look::of(&name);
            for (served, planned) in [(0, 0), (2, 3)] {
                let svg = cake(served, planned, &look);
                // the bottom tier is never cut, so a whole face is always there
                assert_eq!(svg.matches("class=\"eyes\"").count(), 1, "{name}");
                for class in ["pattern", "sprinkles"] {
                    for (x, y, r) in circles(&svg, class) {
                        let on = x + r > x0 && x - r < x1 && y + r > y0 && y - r < y1;
                        assert!(!on, "{name}: a {class} circle on the face at {x},{y}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_cake_holds_no_colour_of_its_own_only_names() {
        for name in many().take(500) {
            for look in [Look::of(&name), Look::epic(&name)] {
                for svg in [cake(0, 3, &look), cake(2, 2, &look), slice_svg(SliceState::Served, &look)] {
                    for at in ["fill=\"", "stroke=\""] {
                        for value in svg.split(at).skip(1) {
                            let value = value.split('"').next().unwrap_or_default();
                            let named = value == "none" || (value.starts_with("var(--") && value.ends_with(')'));
                            assert!(named, "{name}: {at}{value}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn several_cakes_on_a_page_cannot_collide() {
        for name in many().take(500) {
            for look in [Look::of(&name), Look::epic(&name)] {
                for svg in [cake(1, 3, &look), slice_svg(SliceState::Served, &look)] {
                    // `url(` and `#` apart: the literal gate reads an unclosed `url(#` as a reference.
                    for bad in [" id=", concat!("url(", "#"), "<style", "xlink"] {
                        assert!(!svg.contains(bad), "{name}: {bad} in {svg}");
                    }
                }
            }
        }
    }

    #[test]
    fn live_state_changes_the_pose_and_the_cut_and_never_who_the_cake_is() {
        for name in many().take(200) {
            let look = Look::of(&name);
            let who = look.data();
            for (served, planned, mood) in
                [(0, 0, "asleep"), (0, 4, "eager"), (2, 2, "cheeky"), (4, 0, "proud")]
            {
                let svg = cake(served, planned, &look);
                assert!(svg.contains(&who), "{name}: {svg}");
                assert!(svg.contains(&format!("data-mood=\"{mood}\"")), "{name}: {svg}");
                for (class, part) in [("topper", look.topper), ("feet", look.feet), ("plate", look.plate)] {
                    let tag = format!("<g class=\"l-{class}\" data-part=\"{part}\">");
                    assert!(svg.contains(&tag), "{name} {mood}: no {tag}");
                }
            }
        }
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

    #[test]
    fn an_asleep_cake_keeps_a_hand_to_wave_from_the_window_and_an_awake_one_waves() {
        let asleep = cake_svg(&[], &Look::epic("cake shop"), "cake-art epic");
        assert!(asleep.contains("data-mood=\"asleep\""), "{asleep}");
        assert!(asleep.contains("<g class=\"hand\">") && !asleep.contains("<g class=\"wave\">"), "{asleep}");
        let eager = cake_svg(&[SliceState::Planned], &Look::epic("cake shop"), "cake-art epic");
        assert!(eager.contains("<g class=\"wave\">") && !eager.contains("<g class=\"hand\">"), "{eager}");
    }
}
