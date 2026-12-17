//! The requests the agent's server tools send (`/agent/web`, `/agent/site`, `/agent/api`, `/agent/accounts`; `/agent/packages` is
//! guards::packages_body), built in one place so they are tested against the contract the server tests too: contracts/agent-tools/calls.json.

use serde_json::{json, Value};

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("").trim()
}

/// `/agent/web`: exactly one of a search (with its source), a page address or a package; None when the tool was given none or more than one.
pub(super) fn web_body(run_id: &str, args: &Value) -> Option<Value> {
    let (query, url, package) = (
        text(&args["query"]),
        text(&args["url"]),
        text(&args["package"]),
    );
    match (query.is_empty(), url.is_empty(), package.is_empty()) {
        (false, true, true) => {
            let mut body = json!({ "runId": run_id, "query": query });
            if !text(&args["source"]).is_empty() {
                body["source"] = json!(text(&args["source"]));
            }
            Some(body)
        }
        (true, false, true) => Some(json!({ "runId": run_id, "url": url })),
        (true, true, false) => Some(json!({ "runId": run_id, "package": package })),
        _ => None,
    }
}

/// `/agent/site`: the recipe as the model wrote it; the server validates it.
pub(super) fn site_body(run_id: &str, args: &Value) -> Value {
    json!({ "runId": run_id, "recipe": args["recipe"] })
}

/// `/agent/api` and `/agent/accounts`: the tool's own arguments and whether the person already said yes.
pub(super) fn args_body(run_id: &str, args: &Value, confirmed: bool) -> Value {
    json!({ "runId": run_id, "args": args, "confirmed": confirmed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::guards::{install_targets, package_gate, packages_body, Gate};

    /// The same file the server's test reads (backend-wiqo src/routes/agentToolsContract.test.ts): what this app sends must be what it takes.
    const CONTRACT: &str = include_str!("../../../../../contracts/agent-tools/calls.json");

    #[test]
    fn every_request_is_built_as_the_contract_says_and_every_answer_is_read() {
        let contract: Value = serde_json::from_str(CONTRACT).expect("contract parses");
        let run_id = contract["runId"].as_str().unwrap();
        let calls = contract["calls"].as_array().unwrap();
        let tools: Vec<&str> = calls
            .iter()
            .filter_map(|call| call["tool"].as_str())
            .collect();
        assert_eq!(tools, ["web", "make_site", "packages", "api", "accounts"]);
        for call in calls {
            for example in call["examples"].as_array().unwrap() {
                let built = match call["tool"].as_str().unwrap() {
                    "web" => web_body(run_id, &example["toolArgs"]).expect("web args"),
                    "make_site" => site_body(run_id, &example["toolArgs"]),
                    "packages" => packages_body(
                        run_id,
                        &install_targets(example["command"].as_str().unwrap()),
                    ),
                    _ => args_body(run_id, &example["toolArgs"], example["confirmed"] == true),
                };
                assert_eq!(built, example["request"], "{}", call["tool"]);
            }
        }
        // The fields this app reads from the answers.
        let answer = |tool: &str| {
            calls.iter().find(|call| call["tool"] == tool).unwrap()["response"].clone()
        };
        assert!(answer("web")["text"].is_string());
        assert!(
            answer("make_site")["files"].is_object() && answer("make_site")["problems"].is_array()
        );
        assert!(answer("api")["text"].is_string() && answer("api")["ok"].is_boolean());
        assert!(answer("accounts")["needsApproval"].is_object());
        let packages = answer("packages");
        let installs = install_targets(
            "npm install dayjs@1.11.13 -D && pip install requests==2.32.3 && cargo add serde",
        );
        assert!(
            matches!(package_gate(&installs, Some(&packages)), Gate::Refuse(why) if why.contains("serde"))
        );
        assert!(web_body(run_id, &json!({ "query": "a b", "url": "https://x.org" })).is_none());
    }
}
