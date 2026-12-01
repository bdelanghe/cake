//! The one trait a forge implements. cake depends on this and on nothing a forge owns: no path, no
//! URL, no reply shape. A forge turns [`Op`]s into its own wire (a [`Plan`] cake only prints,
//! hashes and hands back), reads its own state into cake's types, and answers the few questions a
//! landing asks.

use anyhow::Result;
use serde::Serialize;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::land::{CheckRun, Checks, Merge, SliceStatus};
use crate::ops::{Capabilities, Op};
use crate::{ChangeRequest, Stack};

/// One step of a forge's wire plan: the slice it serves (a `--only` serve keeps its own) and the
/// forge's own request, serialised exactly as the dry run prints it (and the plan's sha256 hashes
/// it). Only the forge that made it reads `wire`.
#[derive(Debug, Clone)]
pub struct PlanStep {
    pub slice: Option<String>,
    pub wire: Box<RawValue>,
}

impl PlanStep {
    pub fn new(slice: Option<String>, wire: &impl Serialize) -> Result<PlanStep> {
        Ok(PlanStep {
            slice,
            wire: serde_json::value::to_raw_value(wire)?,
        })
    }
}

impl Serialize for PlanStep {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.wire.serialize(s)
    }
}

/// What a forge would be asked, in order.
pub type Plan = Vec<PlanStep>;

/// What is open: the change requests and the native stacks they are in.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub changes: Vec<ChangeRequest>,
    pub stacks: Vec<Stack>,
}

/// A snapshot as the forge's own records (what `cake fetch` writes and `--open`/`--stacks` read).
#[derive(Debug, Clone, Default)]
pub struct Records {
    pub changes: Vec<Value>,
    pub stacks: Vec<Value>,
}

/// A branch's tip on the forge.
#[derive(Debug, Clone, PartialEq)]
pub struct BranchTip {
    pub commit: String,
    /// its root tree, when the forge says (not every forge does)
    pub tree: Option<String>,
}

/// A branch looked up on the forge.
#[derive(Debug, Clone, PartialEq)]
pub enum BranchLookup {
    Found(BranchTip),
    /// the forge has no such branch (or would not say): why, as the forge answered
    Missing { why: String },
}

/// How a merge reads in the dry run and in an error: a headline and the forge's own detail.
#[derive(Debug, Clone, Serialize)]
pub struct MergeView {
    /// the call's headline
    pub headline: String,
    /// its payload, as text
    pub body: String,
    /// all of it, as the forge words it
    pub detail: Value,
}

/// What a merge came to.
#[derive(Debug, Clone, PartialEq)]
pub struct MergeOutcome {
    /// `merged`, `refused`, `failed` (or `pending`: still going when cake stopped waiting)
    pub status: String,
    /// why, when it did not merge
    pub reason: Option<String>,
    /// the forge's whole answer
    pub detail: Value,
    /// the part of it a person reads
    pub summary: String,
}

pub trait Forge {
    /// The forge's name, for messages.
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> Capabilities;
    /// Talks to the real service (not a local stand-in): its branch rules and branch tips are
    /// checked before anything is sent.
    fn is_live(&self) -> bool;

    /// What is open for the branches `heads` (each looked up by head, so more open change requests
    /// than one page holds are read exactly), and the stacks those are in, with the forge's own
    /// records of both.
    fn read(&self, repo: &str, heads: &[String]) -> Result<(Snapshot, Records)>;
    /// A snapshot from records an earlier [`Forge::read`] wrote.
    fn parse(&self, records: &Records) -> Result<Snapshot>;
    /// Per slice (id and head branch, in plan order): the state of its open change request in
    /// `open`, its checks (required or not) and its review state.
    fn status(
        &self,
        repo: &str,
        slices: &[(String, String)],
        open: &[ChangeRequest],
    ) -> Result<Vec<SliceStatus>>;

    /// The forge's own requests for `ops`. A forge says `Unsupported` for an op it cannot do.
    fn translate(&self, repo: &str, ops: &[Op]) -> Result<Plan>;
    /// Where a person reads change request `number`.
    fn change_url(&self, repo: &str, number: u64) -> String;
    /// One step of a plan as a person reads it in the dry run.
    fn show(&self, step: &PlanStep) -> String;
    /// Send a plan; stops at the first refusal. Returns (slice, change request number) in creation
    /// order.
    fn apply(&self, repo: &str, plan: &Plan) -> Result<Vec<(String, u64)>>;

    /// Why `branch` cannot take cake's unsigned slice commits, one line per rule; empty: it can.
    fn unsigned_commit_blockers(&self, repo: &str, branch: &str) -> Result<Vec<String>>;
    /// `branch`'s tip, or why the forge has none.
    fn branch_tip(&self, repo: &str, branch: &str) -> Result<BranchLookup>;

    /// The latest run of each check on `sha`, and the verdict (`accept` names one check whose
    /// failure is accepted).
    fn checks(
        &self,
        repo: &str,
        sha: &str,
        accept: Option<&str>,
    ) -> Result<(Vec<CheckRun>, Checks)>;
    /// When each run of the check `name` on `sha` succeeded (RFC 3339).
    fn green_check_times(&self, repo: &str, sha: &str, name: &str) -> Result<Vec<String>>;
    /// The commit `trunk` and `head` last share.
    fn merge_base(&self, repo: &str, trunk: &str, head: &str) -> Result<String>;
    /// The native stack change request `number` is in.
    fn stack_of(&self, repo: &str, number: u64) -> Result<Option<u64>>;
    /// When change request `number` was merged (RFC 3339).
    fn merged_at(&self, repo: &str, number: u64) -> Result<Option<String>>;

    /// How `merge` reads before it is sent.
    fn describe_merge(&self, repo: &str, merge: &Merge) -> MergeView;
    /// Land it and wait for the outcome.
    fn merge(&self, repo: &str, merge: &Merge) -> Result<MergeOutcome>;
    /// Comment on change request `number`.
    fn comment(&self, repo: &str, number: u64, text: &str) -> Result<()>;
}
