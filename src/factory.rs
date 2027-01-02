//! The Factory area: what T3 Code's workflows are doing, read through the `t3`
//! CLI, plus the few answers the owner can give from here. Nothing is stored and
//! no token is handled; account e-mails never leave this module.

use serde_json::{json, Value};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TIMEOUT: Duration = Duration::from_secs(30);

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)
}

/// The T3 CLI. An app opened from Finder has a short PATH, so look where T3 puts it first.
fn t3() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("HANGAR_T3") { return Some(p.into()); }
    let home = home()?;
    [".t3/bin/t3", ".local/bin/t3"].iter().map(|p| home.join(p)).find(|p| p.is_file())
}

/// Workflow files in ~/.t3/workflows; each file is named after its workflow.
fn lines() -> Vec<String> {
    let Some(dir) = home().map(|h| h.join(".t3/workflows")) else { return vec![] };
    let mut names: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten()
        .filter_map(|e| e.file_name().to_string_lossy().strip_suffix(".ts").map(str::to_string))
        .filter(|n| !n.ends_with(".d"))
        .collect();
    names.sort();
    names
}

/// Optional `~/.t3/workflows/hangar-lines.json`, kept out of any repository:
/// `{"<workflow or id>": {"name": "Shown name", "hidden": true, "needs": "why it has no line yet"}}`.
fn line_info() -> Value {
    home().and_then(|h| std::fs::read(h.join(".t3/workflows/hangar-lines.json")).ok())
        .and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or(Value::Null)
}

/// The lines to offer, their shown names, and the projects still without one.
fn describe(files: Vec<String>, info: &Value) -> (Vec<String>, Value, Vec<Value>) {
    let lines: Vec<String> = files.into_iter().filter(|l| info[l.as_str()]["hidden"] != true).collect();
    let names: serde_json::Map<String, Value> = lines.iter()
        .filter_map(|l| Some((l.clone(), info[l.as_str()]["name"].as_str()?.into()))).collect();
    let pending = info.as_object().into_iter().flatten()
        .filter(|(id, v)| !lines.contains(*id) && v["hidden"] != true && v["needs"].is_string())
        .map(|(id, v)| json!({ "name": v["name"].as_str().unwrap_or(id), "needs": v["needs"] }))
        .collect();
    (lines, names.into(), pending)
}

/// Runs a command with a time limit; its stdout, or what it complained about.
fn run(program: &std::path::Path, args: &[&str]) -> Result<String, String> {
    let mut child = Command::new(program).args(args)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().map_err(|e| format!("{}: {e}", program.display()))?;
    let read = |mut pipe: Box<dyn Read + Send>| std::thread::spawn(move || {
        let mut s = String::new();
        let _ = pipe.read_to_string(&mut s);
        s
    });
    let out = read(Box::new(child.stdout.take().expect("piped")));
    let err = read(Box::new(child.stderr.take().expect("piped")));
    let started = Instant::now();
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if started.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("T3 did not answer in time.".into());
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if status.success() { return Ok(out); }
    let said = if err.trim().is_empty() { out } else { err };
    Err(said.trim().chars().take(400).collect())
}

fn t3_json(args: &[&str]) -> Result<Value, String> {
    let bin = t3().ok_or("The T3 Code CLI was not found.")?;
    let out = run(&bin, args)?;
    let start = out.find(['{', '[']).ok_or("T3 sent no data. Is T3 Code open, with Workflows enabled?")?;
    serde_json::from_str(&out[start..]).map_err(|_| "T3 sent something unexpected.".into())
}

fn text(v: &Value) -> &str { v.as_str().unwrap_or("") }

/// One run as a piece on the floor. `queued` = its last step is waiting for a free slot.
fn piece(run: &Value, asking: bool, queued: bool) -> Value {
    let status = text(&run["status"]);
    let has = |t: &str| run["tags"].as_array().is_some_and(|a| a.iter().any(|x| x == t));
    let pr = run["result"]["pr"].as_str().filter(|u| u.starts_with("https://"));
    let station = match () {
        _ if status == "completed" || has("ready") => "ready",
        _ if queued => "queue",
        _ if has("ci") || has("pr") => "ci",
        _ if has("review") => "review",
        _ if has("code") || has("stuck") => "code",
        _ => "plan",
    };
    let state = match status {
        "stopped" | "cancelled" | "skipped" => "off",
        // A line with no remote ends on a local branch: ready, with no pull request.
        "completed" if pr.is_some() || has("ready") => "done",
        "completed" => "off",
        _ if asking => "you",
        "paused" => "bad",
        _ if queued => "queued",
        _ => "work",
    };
    json!({
        "id": run["runId"], "line": run["workflow"], "title": run["title"],
        "status": status, "station": station, "state": state,
        "startedAt": run["startedAt"], "updatedAt": run["updatedAt"],
        "pr": pr, "detail": run["detail"],
    })
}

/// A question, with the long text the owner has to read before answering.
fn question(q: &Value, runs: &[Value]) -> Value {
    let req = &q["request"];
    let title = runs.iter().find(|r| r["runId"] == q["runId"]).map(|r| r["title"].clone())
        .unwrap_or_else(|| q["runId"].clone());
    let body = req["data"]["summary"].as_str()
        .or_else(|| req["data"]["feedback"].as_str())
        .unwrap_or_else(|| text(&req["title"]));
    json!({
        "run": q["runId"], "name": q["name"], "kind": q["kind"], "title": title,
        "text": body, "choices": req["choices"], "askedAt": q["askedAt"],
    })
}

/// Quota windows per account. Only the account's display name is kept.
fn quota(usage: &Value) -> Value {
    usage["accounts"].as_array().into_iter().flatten()
        .filter_map(|a| {
            let windows: Vec<Value> = a["limits"]["windows"].as_array()?.iter()
                .map(|w| json!({ "label": w["label"], "remaining": w["remainingPercent"], "resetsAt": w["resetsAt"] }))
                .collect();
            Some(json!({ "name": a["displayName"], "windows": windows }))
        })
        .collect()
}

/// A T3 conversation someone is in the middle of, outside any line.
fn chat(t: &Value, project: &str) -> Option<Value> {
    let asking = t["waitingForInput"] == true;
    let busy = ["running", "starting", "queued", "waiting", "preparing"].contains(&text(&t["status"]))
        || t["pendingBackgroundTasks"].as_array().is_some_and(|a| !a.is_empty());
    // Workflow threads already show as pieces.
    let hidden = t["archived"] == true || t["settled"] == true || text(&t["threadId"]).starts_with("workflow:");
    (!hidden && (asking || busy)).then(|| json!({
        "id": t["threadId"], "title": t["title"], "project": project,
        "state": if asking { "you" } else { "work" }, "updatedAt": t["updatedAt"],
        "url": t["link"].as_str().filter(|u| u.starts_with("https://")),
    }))
}

/// Ongoing conversations of the projects named in `hangar-lines.json` under `threads.projects`.
fn chats(info: &Value) -> Vec<Value> {
    let projects: Vec<(String, String)> = info["threads"]["projects"].as_object().into_iter().flatten()
        .filter(|(id, _)| id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && !id.starts_with('-'))
        .map(|(id, name)| (id.clone(), text(name).to_string())).collect();
    // One `t3` call per project, side by side.
    let found: Vec<Value> = std::thread::scope(|scope| {
        let calls: Vec<_> = projects.iter().map(|(id, name)| scope.spawn(move || {
            let list = t3_json(&["thread", "list", "--project", id, "--json"]).unwrap_or(Value::Null);
            list.as_array().into_iter().flatten().filter_map(|t| chat(t, name)).collect::<Vec<_>>()
        })).collect();
        calls.into_iter().flat_map(|c| c.join().unwrap_or_default()).collect()
    });
    let mut found = found;
    found.sort_by(|a, b| text(&b["updatedAt"]).cmp(text(&a["updatedAt"])));
    found
}

/// Memory in use, from `vm_stat`: what is wired, active or held by the compressor.
fn memory_used(vm_stat: &str, total: u64) -> Option<f64> {
    let page: u64 = vm_stat.split("page size of ").nth(1)?.split_whitespace().next()?.parse().ok()?;
    let pages = |name: &str| vm_stat.lines().find_map(|l| l.strip_prefix(name)?.trim().trim_end_matches('.').parse::<u64>().ok());
    let used = pages("Pages active:")? + pages("Pages wired down:")? + pages("Pages occupied by compressor:").unwrap_or(0);
    (total > 0).then(|| ((used * page) as f64 / total as f64).min(1.0))
}

fn machine() -> Value {
    let tool = |path: &str, args: &[&str]| run(std::path::Path::new(path), args).ok();
    let number = |key: &str| tool("/usr/sbin/sysctl", &["-n", key])?.trim().parse::<u64>().ok();
    let memory = number("hw.memsize").and_then(|total| memory_used(&tool("/usr/bin/vm_stat", &[])?, total));
    let cpu = number("hw.ncpu").and_then(|cores| {
        let sum: f64 = tool("/bin/ps", &["-A", "-o", "%cpu="])?.lines().filter_map(|l| l.trim().replace(',', ".").parse::<f64>().ok()).sum();
        Some((sum / (cores.max(1) as f64 * 100.0)).min(1.0))
    });
    let disk = home().and_then(|h| {
        let out = tool("/bin/df", &["-k", h.to_str()?])?;
        let mut cols = out.lines().nth(1)?.split_whitespace().skip(1);
        let (total, _, free): (f64, Option<&str>, f64) = (cols.next()?.parse().ok()?, cols.next(), cols.next()?.parse().ok()?);
        (total > 0.0).then(|| 1.0 - free / total)
    });
    json!({ "memory": memory, "cpu": cpu, "disk": disk })
}

/// Reuses an answer for a while, so polling doesn't start a process every time.
fn cached(slot: &Mutex<Option<(Instant, Value)>>, age: Duration, make: impl FnOnce() -> Option<Value>) -> Value {
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, v)) = slot.as_ref() {
        if at.elapsed() < age { return v.clone(); }
    }
    match make() {
        Some(v) => { *slot = Some((Instant::now(), v.clone())); v }
        None => slot.as_ref().map(|(_, v)| v.clone()).unwrap_or(Value::Null),
    }
}

static STATE: Mutex<Option<(Instant, Value)>> = Mutex::new(None);
static CHATS: Mutex<Option<(Instant, Value)>> = Mutex::new(None);
static QUOTA: Mutex<Option<(Instant, Value)>> = Mutex::new(None);

fn forget_state() {
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn read_state() -> Value {
    let (lines, names, pending) = describe(lines(), &line_info());
    let available = t3().is_some() && !lines.is_empty();
    let mut state = json!({
        "available": available, "error": null, "readAt": now(), "lines": &lines, "names": names, "pending": pending,
        "pieces": [], "chats": [], "questions": [], "quota": [], "machine": { "memory": null, "cpu": null, "disk": null },
    });
    if !available { return state; }
    state["machine"] = machine();
    state["chats"] = cached(&CHATS, Duration::from_secs(15), || Some(chats(&line_info()).into()));
    let quota = cached(&QUOTA, Duration::from_secs(60), || t3_json(&["usage", "limits"]).ok().map(|u| quota(&u)));
    if !quota.is_null() { state["quota"] = quota; }
    let read = || -> Result<(Value, Value), String> {
        Ok((t3_json(&["workflow", "list", "--json", "--limit", "30"])?, t3_json(&["workflow", "questions", "--json"])?))
    };
    match read() {
        Err(e) => state["error"] = e.into(),
        Ok((list, questions)) => {
            // A run whose workflow file is gone can't be driven from here any more.
            let runs: Vec<Value> = list.as_array().into_iter().flatten()
                .filter(|r| lines.iter().any(|l| r["workflow"] == l.as_str())).cloned().collect();
            let asked = questions.as_array().cloned().unwrap_or_default();
            state["pieces"] = runs.iter().map(|r| {
                let asking = asked.iter().any(|q| q["runId"] == r["runId"]);
                // Only a running piece can be waiting for a slot; `list` doesn't say.
                let queued = !asking && r["status"] == "running" && show(text(&r["runId"])).is_ok_and(|s| {
                    s["steps"].as_array().and_then(|a| a.last()).is_some_and(|l| l["kind"] == "queue" && l["status"] == "running")
                });
                piece(r, asking, queued)
            }).collect();
            state["questions"] = asked.iter().map(|q| question(q, &runs)).collect();
        }
    }
    state
}

fn now() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // Days-to-civil, enough for a timestamp the page can parse.
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest / 60 % 60, rest % 60)
}

fn run_id(id: &str) -> Result<&str, String> {
    (!id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(id).ok_or_else(|| "Unknown piece.".into())
}

fn show(id: &str) -> Result<Value, String> {
    t3_json(&["workflow", "show", run_id(id)?, "--json"])
}

fn detail(id: &str) -> Result<Value, String> {
    let shown = show(id)?;
    let run = &shown["run"];
    let asking = t3_json(&["workflow", "questions", "--json"])?.as_array().is_some_and(|a| a.iter().any(|q| q["runId"] == id));
    let steps = shown["steps"].as_array().cloned().unwrap_or_default();
    let queued = !asking && run["status"] == "running"
        && steps.last().is_some_and(|l| l["kind"] == "queue" && l["status"] == "running");
    Ok(json!({
        "ok": true,
        "piece": piece(run, asking, queued),
        "steps": steps.iter().map(step).collect::<Vec<_>>(),
        "notes": run["result"]["notes"].as_array().cloned().unwrap_or_default(),
        "feedback": run["result"]["feedback"].as_str().filter(|s| !s.is_empty()),
    }))
}

fn step(s: &Value) -> Value {
    let r = &s["result"];
    let said = s["said"].as_str()
        .or_else(|| r["summary"].as_str())
        .or_else(|| r["choice"].as_str())
        .or_else(|| (r["ok"] == false).then(|| text(&r["log"])))
        .or_else(|| s["detail"].as_str());
    json!({
        "name": s["name"], "kind": s["kind"], "status": s["status"],
        "startedAt": s["startedAt"], "endedAt": s["endedAt"], "text": said,
    })
}

/// Answers a question that is open right now, with one of its own choices.
fn answer(body: &Value) -> Result<Value, String> {
    let (id, name, choice) = (run_id(text(&body["run"]))?, text(&body["name"]), text(&body["choice"]));
    let open = t3_json(&["workflow", "questions", "--json"])?;
    let question = open.as_array().into_iter().flatten()
        .find(|q| q["runId"] == id && q["name"] == name)
        .ok_or("That question is no longer open.")?;
    if !question["request"]["choices"].as_array().is_some_and(|c| c.iter().any(|x| x == choice)) {
        return Err("That is not one of the choices.".into());
    }
    let mut reply = json!({ "choice": choice });
    let reason = text(&body["reason"]).trim();
    if !reason.is_empty() { reply["reason"] = reason.into(); }
    let bin = t3().ok_or("The T3 Code CLI was not found.")?;
    run(&bin, &["workflow", "signal", &reply.to_string(), "--run", id, "--wait", name])?;
    Ok(json!({ "ok": true }))
}

/// A readable, unique key: it names the run and, in the pilot line, its branch.
fn key(title: &str, secs: u64) -> String {
    let slug: String = title.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let slug = slug.split('-').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-");
    let slug: String = slug.chars().take(32).collect();
    format!("{}-{secs}", if slug.is_empty() { "piece" } else { slug.trim_end_matches('-') })
}

fn start(body: &Value) -> Result<Value, String> {
    let (line, title, request) = (text(&body["line"]), text(&body["title"]).trim(), text(&body["request"]).trim());
    if !lines().iter().any(|l| l == line) { return Err("Unknown line.".into()); }
    if title.is_empty() || request.is_empty() { return Err("Give the request a title and a description.".into()); }
    let key = key(title, SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0));
    let input = json!({ "key": key, "title": title, "request": request }).to_string();
    let started = t3_json(&["workflow", "start", line, "--input", &input, "--key", &key, "--json"])?;
    Ok(json!({ "ok": true, "id": started["run"]["runId"] }))
}

fn cancel(body: &Value) -> Result<Value, String> {
    let id = run_id(text(&body["run"]))?;
    let bin = t3().ok_or("The T3 Code CLI was not found.")?;
    run(&bin, &["workflow", "cancel", id, "--reason", "Cancelled from Project Hangar"])?;
    Ok(json!({ "ok": true }))
}

/// `/api/factory/*`. `id` is the decoded query parameter of the piece route.
pub fn route(method: &str, route: &str, id: &str, body: &[u8]) -> Option<String> {
    let body = || serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
    let result = match (method, route) {
        ("GET", "/api/factory/state") => {
            return Some(cached(&STATE, Duration::from_secs(3), || Some(read_state())).to_string());
        }
        ("GET", "/api/factory/piece") => detail(id),
        ("POST", "/api/factory/answer") => answer(&body()),
        ("POST", "/api/factory/start") => start(&body()),
        ("POST", "/api/factory/cancel") => cancel(&body()),
        _ => return None,
    };
    if method == "POST" { forget_state(); }
    Some(result.unwrap_or_else(|e| json!({ "ok": false, "error": e })).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_run(status: &str, tags: &[&str], pr: Option<&str>) -> Value {
        json!({ "runId": "ab12", "workflow": "line", "title": "T", "status": status, "tags": tags, "result": { "pr": pr } })
    }

    #[test]
    fn places_each_run_on_the_floor() {
        let at = |r: Value, asking, queued| {
            let p = piece(&r, asking, queued);
            (p["station"].as_str().unwrap().to_string(), p["state"].as_str().unwrap().to_string())
        };
        let is = |station: &str, state: &str| (station.to_string(), state.to_string());
        assert_eq!(at(a_run("waiting", &["plan"], None), true, false), is("plan", "you"));
        assert_eq!(at(a_run("running", &["plan"], None), false, true), is("queue", "queued"));
        assert_eq!(at(a_run("waiting", &["code"], None), false, false), is("code", "work"));
        assert_eq!(at(a_run("paused", &["pr"], None), false, false), is("ci", "bad"));
        assert_eq!(at(a_run("completed", &["ready"], Some("https://github.com/o/r/pull/1")), false, false), is("ready", "done"));
        assert_eq!(at(a_run("stopped", &["stuck"], None), false, false), is("code", "off"));
        assert!(piece(&a_run("completed", &[], Some("javascript:x")), false, false)["pr"].is_null());
    }

    #[test]
    fn names_hides_and_explains_lines() {
        let info = json!({ "a": { "name": "Alpha" }, "test": { "hidden": true }, "b": { "name": "Beta", "needs": "CI" } });
        let (lines, names, pending) = describe(vec!["a".into(), "test".into(), "c".into()], &info);
        assert_eq!(lines, ["a", "c"]);
        assert_eq!(names, json!({ "a": "Alpha" }));
        assert_eq!(pending, [json!({ "name": "Beta", "needs": "CI" })]);
    }

    #[test]
    fn shows_only_conversations_in_progress() {
        let t = |id: &str, status: &str, asking: bool| json!({ "threadId": id, "status": status, "waitingForInput": asking, "title": "T" });
        assert_eq!(chat(&t("a", "running", false), "P").unwrap()["state"], "work");
        assert_eq!(chat(&t("a", "idle", true), "P").unwrap()["state"], "you");
        assert!(chat(&t("a", "idle", false), "P").is_none());
        assert!(chat(&t("workflow:x", "running", false), "P").is_none());
    }

    #[test]
    fn a_line_without_a_remote_still_ends_ready() {
        assert_eq!(piece(&a_run("completed", &["ready"], None), false, false)["state"], "done");
    }

    #[test]
    fn quota_drops_account_emails() {
        let usage = json!({ "accounts": [{ "id": "x", "email": "someone@example.com", "displayName": "Work",
            "limits": { "windows": [{ "label": "Session", "remainingPercent": 68 }] } }] });
        let out = quota(&usage).to_string();
        assert!(out.contains("Work") && out.contains("68") && !out.contains("example.com"));
    }

    #[test]
    fn a_question_carries_the_plan_and_the_piece_title() {
        let q = json!({ "runId": "ab12", "name": "approve/1", "kind": "plan",
            "request": { "title": "Plan: T. long", "choices": ["approve"], "data": { "summary": "the plan" } } });
        let out = question(&q, &[a_run("waiting", &[], None)]);
        assert_eq!((out["title"].as_str(), out["text"].as_str()), (Some("T"), Some("the plan")));
    }

    #[test]
    fn keys_are_safe_for_a_branch_name() {
        assert_eq!(key("Fix: the % bug!", 7), "fix-the-bug-7");
        assert_eq!(key("ção", 7), "o-7");
        assert_eq!(key("../..", 7), "piece-7");
        assert!(run_id("--help").is_err() && run_id("ab12").is_ok());
    }

    #[test]
    fn reads_memory_from_vm_stat() {
        let vm = "Mach Virtual Memory Statistics: (page size of 100 bytes)\nPages active:   2.\nPages wired down:  2.\nPages occupied by compressor: 1.\n";
        assert_eq!(memory_used(vm, 1000), Some(0.5));
        assert_eq!(memory_used("nothing", 1000), None);
    }
}
