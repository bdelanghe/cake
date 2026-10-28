//! `cake-gh-gen subset <api.github.com.json> <commit>` | `cake-gh-gen generate`
//! (run from the workspace root).

use anyhow::{Result, bail};

const SUBSET: &str = "crates/cake-gh/spec/github-subset.json";
const GENERATED: &str = "crates/cake-gh/src/generated.rs";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("subset") => {
            let (Some(spec), Some(commit)) = (args.get(1), args.get(2)) else {
                bail!("usage: cake-gh-gen subset <api.github.com.json> <commit>");
            };
            let spec: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(spec)?)?;
            let s = cake_gh_gen::subset(&spec, commit)?;
            std::fs::create_dir_all("crates/cake-gh/spec")?;
            std::fs::write(SUBSET, serde_json::to_string_pretty(&s)? + "\n")?;
            println!("wrote {SUBSET}");
        }
        Some("generate") => {
            let s: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(SUBSET)?)?;
            std::fs::write(GENERATED, cake_gh_gen::generate(&s)?)?;
            println!("wrote {GENERATED}");
        }
        _ => bail!("usage: cake-gh-gen subset <api.github.com.json> <commit> | generate"),
    }
    Ok(())
}
