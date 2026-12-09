//! Every stack request of a plan order on a line of its own, in the order it is sent: the request and
//! each pull request it names. They are the kept requests that are sent, not ones read again.

use super::{PlanScope, Value, comment};

/// A stack request's pull requests: `#7`, or the slice whose pull request the order makes first.
fn members(body: &Value) -> String {
    let each = |v: &Value| match (v.as_u64(), v["$pr"].as_str()) {
        (Some(n), _) => format!("#{n}"),
        (_, Some(slice)) => format!("the pull request of {slice}"),
        _ => v.to_string(),
    };
    let list: Vec<String> = body["pull_requests"].as_array().into_iter().flatten().map(each).collect();
    list.join(", ")
}

pub fn lines(repo: &str, scope: &PlanScope) -> Vec<String> {
    let (apart, made) = (&scope.stacks.apart, &scope.stacks.made);
    let number = |path: &str| path.rsplit('/').nth(1).unwrap_or("").to_string();
    let mut does: Vec<String> = apart
        .iter()
        .map(|r| {
            // every member by number: the signer sees which pull requests leave the stack
            let n: u64 = number(&r.path).parse().unwrap_or(0);
            let held = scope
                .stacks
                .members
                .iter()
                .find(|(s, _)| *s == n)
                .map(|(_, m)| m.iter().map(|x| format!("#{x}")).collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            format!("before the first slice: takes stack #{n} (holding {held}) apart")
        })
        .collect();
    does.extend(made.iter().map(|r| {
        let what = if r.path.ends_with("/add") {
            format!("adds to stack #{}", number(&r.path))
        } else {
            "makes a stack, bottom first".to_string()
        };
        format!("after the last slice: {what}: {}", members(&r.body))
    }));
    let n = does.len();
    does.iter()
        .enumerate()
        .map(|(i, d)| comment(&format!("{repo}: stack request {} of {n}, {d}", i + 1)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::StackRequests;
    use super::*;

    #[test]
    fn each_request_is_a_line_with_every_pull_request_it_names() {
        let req = |path: &str, body: Value| cake_gh::Request {
            method: "POST".into(),
            path: path.into(),
            body,
            slice: None,
        };
        let scope = PlanScope {
            branches: vec![],
            requests_sha256: String::new(),
            stacks: StackRequests {
                apart: vec![
                    req("/repos/o/r/stacks/3/unstack", Value::Null),
                    req("/repos/o/r/stacks/4/unstack", Value::Null),
                ],
                made: vec![
                    req("/repos/o/r/stacks", serde_json::json!({"pull_requests": [7, {"$pr": "pr/2"}]})),
                    req("/repos/o/r/stacks/5/add", serde_json::json!({"pull_requests": [9]})),
                ],
                members: vec![(3, vec![10, 11]), (4, vec![12])],
            },
            wip: Default::default(),
            order_sha256: String::new(),
        };
        assert_eq!(
            lines("o/r", &scope),
            [
                "# o/r: stack request 1 of 4, before the first slice: takes stack #3 (holding #10 #11) apart",
                "# o/r: stack request 2 of 4, before the first slice: takes stack #4 (holding #12) apart",
                "# o/r: stack request 3 of 4, after the last slice: makes a stack, bottom first: #7, the pull request of pr/2",
                "# o/r: stack request 4 of 4, after the last slice: adds to stack #5: #9",
            ]
        );
    }
}
