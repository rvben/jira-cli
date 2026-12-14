use std::process::Command;

use assert_cmd::prelude::*;
use jira_cli::output::exit_codes;
use jira_cli::test_support::{isolate_command, write_config};
use tempfile::TempDir;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn config_fixture() -> &'static str {
    r#"
[default]
host = "work.atlassian.net"
email = "me@example.com"
token = "secret-token"
"#
}

/// A `jira` invocation whose config lives in `dir` and whose `JIRA_*` variables
/// start out unset.
///
/// The child is handed its own environment instead of inheriting one this
/// process mutated. That keeps a real `JIRA_TOKEN` in the developer's shell out
/// of the test, and it means these tests need no cross-process lock, so adding
/// one does not push another over a lock timeout.
fn jira_cmd(dir: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("jira").unwrap();
    isolate_command(&mut cmd, dir.path()).env("NO_COLOR", "1");
    cmd
}

/// Every test that runs the `jira` binary isolates it from the developer's
/// environment: the line after each spawn calls `isolate_command`, which
/// `jira_cmd` does for most tests.
#[test]
fn every_spawn_of_the_binary_is_isolated() {
    let spawn = concat!("cargo_bin(", "\"jira\")");
    let tests = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut files = vec![];
    for entry in std::fs::read_dir(&tests).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
        } else {
            files.push(path);
        }
    }
    let mut spawns = 0;
    let mut unisolated = vec![];
    for file in files
        .iter()
        .filter(|f| f.extension().is_some_and(|e| e == "rs"))
    {
        let source = std::fs::read_to_string(file).unwrap();
        let lines: Vec<&str> = source.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            if line.contains(spawn) {
                spawns += 1;
                if !lines
                    .get(index + 1)
                    .is_some_and(|next| next.contains("isolate_command("))
                {
                    unisolated.push(format!("{}:{}", file.display(), index + 1));
                }
            }
        }
    }
    assert!(
        spawns >= 2,
        "the scan found {spawns} spawns; it must see jira_cmd's"
    );
    assert!(
        unisolated.is_empty(),
        "spawn through jira_cmd, or call isolate_command on the next line: {unisolated:?}"
    );
}

#[test]
fn config_show_auto_json_when_piped() {
    let dir = TempDir::new().unwrap();
    let config_path = write_config(dir.path(), config_fixture()).unwrap();

    let output = jira_cmd(&dir).args(["config", "show"]).output().unwrap();

    assert!(output.status.success());
    assert!(output.stderr.is_empty());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["configPath"], config_path.display().to_string());
    assert_eq!(json["host"], "work.atlassian.net");
    assert_eq!(json["email"], "me@example.com");
    assert_eq!(json["tokenMasked"], "***oken");
}

/// `config show` reports the theme `jira tui` will use, and names an unknown
/// one as written, with a warning, instead of failing.
#[test]
fn config_show_reports_the_theme_the_tui_uses() {
    let dir = TempDir::new().unwrap();
    write_config(dir.path(), config_fixture()).unwrap();
    let show = |theme: Option<&str>| {
        let mut cmd = jira_cmd(&dir);
        if let Some(theme) = theme {
            cmd.env("JIRA_THEME", theme);
        }
        let output = cmd.args(["config", "show"]).output().unwrap();
        assert!(output.status.success(), "{theme:?}");
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_json_keys_match_schema("config show", &json, &[]);
        json
    };

    let unset = show(None);
    assert_eq!(unset["theme"], "default");
    assert_eq!(unset["warnings"], serde_json::json!([]));

    let named = show(Some("Terminal"));
    assert_eq!(named["theme"], "terminal");
    assert_eq!(named["warnings"], serde_json::json!([]));

    let unknown = show(Some("solarized"));
    assert_eq!(unknown["theme"], "solarized");
    let warning = unknown["warnings"][0].as_str().unwrap();
    assert!(
        warning.contains("solarized") && warning.contains("default, terminal, mono"),
        "{warning}"
    );
}

#[test]
fn config_init_auto_json_when_piped() {
    let dir = TempDir::new().unwrap();

    let output = jira_cmd(&dir).args(["config", "init"]).output().unwrap();

    assert!(output.status.success());
    assert!(output.stderr.is_empty());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        json["configPath"],
        dir.path()
            .join("jira")
            .join("config.toml")
            .display()
            .to_string()
    );
    assert_eq!(
        json["tokenInstructions"],
        "https://id.atlassian.com/manage-profile/security/api-tokens"
    );
    assert_eq!(
        json["example"]["default"]["host"],
        "mycompany.atlassian.net"
    );
    assert!(json["pathResolution"].as_str().is_some());
    assert!(json["recommendedPermissions"].as_str().is_some());
    // configExists reflects whether the config file was present at the time of the call
    assert_eq!(json["configExists"], false);
}

#[test]
fn init_alias_matches_config_init_json_contract() {
    let dir = TempDir::new().unwrap();

    let output = jira_cmd(&dir).args(["init"]).output().unwrap();

    assert!(output.status.success());
    assert!(output.stderr.is_empty());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        json["configPath"],
        dir.path()
            .join("jira")
            .join("config.toml")
            .display()
            .to_string()
    );
    assert_eq!(
        json["tokenInstructions"],
        "https://id.atlassian.com/manage-profile/security/api-tokens"
    );
}

#[test]
fn config_show_invalid_config_returns_input_exit_code() {
    let dir = TempDir::new().unwrap();

    let output = jira_cmd(&dir).args(["config", "show"]).output().unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    assert!(output.stdout.is_empty());

    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("No Jira host configured"));
}

/// Parse the structured error envelope. In machine-readable mode the whole of
/// stderr is the envelope and nothing else, so a caller can pipe stderr
/// straight into a JSON parser. Locating the envelope by line would accept a
/// stray prose line alongside it, which is the defect this asserts against.
fn error_envelope(stderr: &str) -> serde_json::Value {
    let envelope: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap_or_else(|e| {
        panic!("the whole of stderr must parse as one JSON error envelope ({e}), got:\n{stderr}")
    });
    assert!(
        envelope.get("error").is_some(),
        "envelope needs an `error` key, got: {envelope}"
    );
    envelope
}

#[tokio::test]
async fn epic_create_and_update_work_through_cli_with_json_output() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "fields": {"issuetype": {"name": "Epic"}}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "fields": {"issuetype": {"name": "Story"}}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/rest/api/3/issue"))
        .and(body_partial_json(
            serde_json::json!({"fields": {"parent": {"key": "PROJ-9"}}}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "id": "1", "key": "PROJ-1", "self": "http://example.invalid/issue/1"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .and(body_partial_json(
            serde_json::json!({"fields": {"parent": {"key": "PROJ-9"}}}),
        ))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(
        &server,
        &[
            "-o", "json", "issues", "create", "-p", "PROJ", "-t", "Story", "-s", "Story", "--epic",
            "PROJ-9",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["epic"], "PROJ-9");
    assert!(result.get("parent").is_none());
    assert_json_keys_match_schema("issues create", &result, &[]);
    let output = run_jira_against(
        &server,
        &[
            "-o", "json", "issues", "update", "PROJ-1", "--epic", "PROJ-9",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["updated"], true);
    assert_json_keys_match_schema("issues update", &result, &[]);
}

#[tokio::test]
async fn invalid_priority_returns_json_input_error_with_choices_before_writing() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-1/editmeta"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"fields": {
                "priority": {"allowedValues": [{"id": "3", "name": "3 - Medium"}]}
            }})),
        )
        .mount(&server)
        .await;
    let output = run_jira_against(
        &server,
        &[
            "-o",
            "json",
            "issues",
            "update",
            "PROJ-1",
            "--priority",
            "Urgent",
        ],
    );
    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    assert!(output.stdout.is_empty());
    let envelope = error_envelope(&String::from_utf8(output.stderr).unwrap());
    assert_eq!(envelope["error"]["kind"], "invalid_input");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .unwrap()
            .contains("3 - Medium")
    );
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|request| request.method == "GET")
    );
}

#[tokio::test]
async fn epic_and_parent_flags_conflict_without_contacting_jira() {
    let server = MockServer::start().await;
    let output = run_jira_against(
        &server,
        &[
            "issues", "create", "-p", "PROJ", "-s", "Story", "--epic", "PROJ-9", "--parent",
            "PROJ-8",
        ],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot be used with"));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[test]
fn config_remove_emits_declared_json_contract() {
    let dir = TempDir::new().unwrap();
    let path = write_config(
        dir.path(),
        "[default]\nhost = \"first.atlassian.net\"\ntoken = \"tok1\"\n\n\
         [profiles.work]\nhost = \"work.atlassian.net\"\ntoken = \"tok2\"\n",
    )
    .unwrap();

    let output = jira_cmd(&dir)
        .args(["config", "remove", "work", "--yes"])
        .output()
        .unwrap();

    assert!(output.status.success(), "removal must succeed");

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout must be JSON when piped, got {:?}: {e}",
            output.stdout
        )
    });

    // Exactly the fields `jira schema` declares for `config remove`.
    assert_eq!(json["profile"], "work");
    assert_eq!(json["removed"], true);
    let keys: Vec<&str> = json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, vec!["profile", "removed"], "output must match schema");

    // The JSON must not lie about what happened on disk.
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(!content.contains("work.atlassian.net"), "work must be gone");
    assert!(content.contains("first.atlassian.net"), "default preserved");
}

#[test]
fn config_remove_missing_profile_is_not_found() {
    let dir = TempDir::new().unwrap();
    write_config(
        dir.path(),
        "[default]\nhost = \"first.atlassian.net\"\ntoken = \"tok1\"\n\n\
         [profiles.work]\nhost = \"work.atlassian.net\"\ntoken = \"tok2\"\n",
    )
    .unwrap();

    let output = jira_cmd(&dir)
        .args(["config", "remove", "nosuchprofile", "--yes"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::NOT_FOUND));
    assert!(output.stdout.is_empty(), "no data on stdout for a failure");

    let stderr = String::from_utf8(output.stderr).unwrap();
    let envelope = error_envelope(&stderr);
    assert_eq!(envelope["error"]["kind"], "not_found");
    let message = envelope["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("nosuchprofile"),
        "names the profile asked for"
    );
    assert!(
        message.contains("work"),
        "lists what is available: {message}"
    );
}

#[test]
fn unknown_profile_selection_is_not_found() {
    let dir = TempDir::new().unwrap();
    write_config(dir.path(), config_fixture()).unwrap();

    let output = jira_cmd(&dir)
        .args(["--profile", "nosuchprofile", "config", "show"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::NOT_FOUND));

    let stderr = String::from_utf8(output.stderr).unwrap();
    let envelope = error_envelope(&stderr);
    assert_eq!(envelope["error"]["kind"], "not_found");
}

#[test]
fn unknown_profile_with_no_named_profiles_does_not_render_an_empty_list() {
    let dir = TempDir::new().unwrap();
    // `config_fixture` defines [default] only, so there are no named profiles.
    write_config(dir.path(), config_fixture()).unwrap();

    let output = jira_cmd(&dir)
        .args(["--profile", "nosuchprofile", "config", "show"])
        .output()
        .unwrap();

    let stderr = String::from_utf8(output.stderr).unwrap();
    let message = error_envelope(&stderr)["error"]["message"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        !message.trim_end().ends_with("Available:"),
        "an empty profile list must not be rendered as a value: {message}"
    );
}

#[test]
fn completions_install_powershell_returns_input_error() {
    let output = jira_cmd(&TempDir::new().unwrap())
        .args(["completions", "powershell", "--install"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    assert!(output.stdout.is_empty());

    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("not supported"));
    assert!(stderr.to_lowercase().contains("redirect"));
}

// ── issues update end-to-end (binary + mock server) ──────────────────────────

/// Run the `jira` binary against a MockServer. Sets all required env vars, runs
/// the process to completion, and returns its output.
fn run_jira_against(server: &MockServer, args: &[&str]) -> std::process::Output {
    let dir = TempDir::new().unwrap();
    jira_cmd(&dir)
        .args(args)
        // JiraClient::new preserves the http:// scheme, so the MockServer URI
        // works as JIRA_HOST.
        .env("JIRA_HOST", server.uri())
        .env("JIRA_EMAIL", "test@example.com")
        .env("JIRA_TOKEN", "test-token")
        .output()
        .unwrap()
}

#[tokio::test]
async fn myself_emits_the_email_field_it_declares() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accountId": "user-abc-123",
            "displayName": "Test User",
            "emailAddress": "test@example.com"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["myself", "--json"]);
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["accountId"], "user-abc-123");
    assert_eq!(json["displayName"], "Test User");
    assert_eq!(
        json["email"], "test@example.com",
        "schema declares `email`, so it must be emitted"
    );
}

#[tokio::test]
async fn myself_renders_a_withheld_email_as_null_rather_than_dropping_it() {
    let server = MockServer::start().await;

    // Jira omits emailAddress entirely when the account's email is private.
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accountId": "user-private-456",
            "displayName": "Private User"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["myself", "--json"]);
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let obj = json.as_object().unwrap();
    assert!(
        obj.contains_key("email"),
        "a withheld email must still appear as a key, not vanish: {json}"
    );
    assert!(
        json["email"].is_null(),
        "a withheld email must be null, never an empty string: {json}"
    );
}

#[tokio::test]
async fn doctor_verifies_authentication_project_access_and_write_safety() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accountId": "user-abc-123",
            "displayName": "Test User",
            "emailAddress": "test@example.com"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/project/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "values": [{
                "id": "10000",
                "key": "TST",
                "name": "Test",
                "projectTypeKey": "software"
            }],
            "total": 1,
            "startAt": 0,
            "isLast": true
        })))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["doctor", "--json"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["user"]["displayName"], "Test User");
    assert_eq!(result["projectCount"], 1);
    let names: Vec<&str> = result["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|check| check["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "configuration",
            "deployment",
            "authentication",
            "projects",
            "write_safety"
        ]
    );
    assert_json_keys_match_schema("doctor", &result, &[]);
}

async fn mount_server_info(server: &MockServer, info: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path("/rest/api/2/serverInfo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(info))
        .mount(server)
        .await;
}

/// A Data Center site does not serve REST API v3, so a v3 profile would fail on
/// every request with a bare 404. Doctor names the mismatch before trying.
#[tokio::test]
async fn doctor_reports_a_data_center_site_configured_for_api_v3() {
    let server = MockServer::start().await;
    mount_server_info(
        &server,
        serde_json::json!({"baseUrl": server.uri(), "version": "10.3.25", "deploymentType": "DataCenter"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(404))
        .expect(0)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["doctor", "--json"]);

    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], false);
    let check = doctor_check(&result, "deployment");
    assert_eq!(check["ok"], false);
    let detail = check["detail"].as_str().unwrap();
    assert!(
        detail.contains(
            "runs Jira Data Center 10.3.25, which serves REST API v2, but this profile uses v3"
        ),
        "{detail}"
    );
    // The credentials come from the environment, which a new profile would not override.
    assert!(detail.contains("Set JIRA_API_VERSION=2."), "{detail}");
    assert_eq!(doctor_check(&result, "authentication")["detail"], "not run");
    assert_json_keys_match_schema("doctor", &result, &[]);
}

/// Jira Cloud has retired REST API v2 search, so a v2 profile authenticates and
/// then fails on search. Doctor catches it, and a stored profile is fixed by setup.
#[tokio::test]
async fn doctor_reports_a_cloud_site_configured_for_api_v2() {
    let server = MockServer::start().await;
    mount_server_info(
        &server,
        serde_json::json!({"baseUrl": server.uri(), "deploymentType": "Cloud"}),
    )
    .await;
    let dir = TempDir::new().unwrap();
    write_config(
        dir.path(),
        &format!(
            "[profiles.\"work team\"]\nhost = \"{}\"\nemail = \"me@example.com\"\napi_version = 2\ntoken = \"t\"\ncredential_store = \"file\"\n",
            server.uri()
        ),
    )
    .unwrap();

    let output = jira_cmd(&dir)
        .args(["--profile", "work team", "doctor", "--json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let detail = doctor_check(&result, "deployment")["detail"]
        .as_str()
        .unwrap();
    assert!(
        detail.contains("runs Jira Cloud, which needs REST API v3, but this profile uses v2"),
        "{detail}"
    );
    assert!(
        detail.contains("Run `jira init --profile 'work team'`"),
        "{detail}"
    );
}

#[tokio::test]
async fn doctor_reports_a_personal_access_token_sent_to_cloud() {
    let server = MockServer::start().await;
    mount_server_info(
        &server,
        serde_json::json!({"baseUrl": server.uri(), "deploymentType": "Cloud"}),
    )
    .await;
    let dir = TempDir::new().unwrap();
    write_config(
        dir.path(),
        &format!(
            "[profiles.work]\nhost = \"{}\"\nauth_type = \"pat\"\napi_version = 3\ntoken = \"t\"\ncredential_store = \"file\"\n",
            server.uri()
        ),
    )
    .unwrap();

    let output = jira_cmd(&dir)
        .args(["--profile", "work", "doctor", "--json"])
        .env("JIRA_AUTH_TYPE", "pat")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let detail = doctor_check(&result, "deployment")["detail"]
        .as_str()
        .unwrap();
    assert!(
        detail.contains(
            "which takes an email and API token, but this profile sends a personal access token"
        ),
        "{detail}"
    );
    // The variable overrides the stored profile, so it is the setting to change.
    assert!(detail.contains("Set JIRA_AUTH_TYPE=basic."), "{detail}");
}

/// A profile that fits its site reports what the site runs and carries on.
#[tokio::test]
async fn doctor_reports_what_a_matching_site_runs() {
    let server = MockServer::start().await;
    mount_server_info(
        &server,
        serde_json::json!({"baseUrl": server.uri(), "version": "9.12.4", "deploymentType": "Server"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/2/myself"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "name": "me", "displayName": "Data Center User"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/2/project"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .expect(1)
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    write_config(
        dir.path(),
        &format!(
            "[default]\nhost = \"{}\"\nauth_type = \"pat\"\napi_version = 2\ntoken = \"t\"\ncredential_store = \"file\"\n",
            server.uri()
        ),
    )
    .unwrap();

    let output = jira_cmd(&dir).args(["doctor", "--json"]).output().unwrap();

    assert!(output.status.success(), "{output:?}");
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let check = doctor_check(&result, "deployment");
    assert_eq!(check["ok"], true);
    assert_eq!(check["detail"], "Jira Data Center 9.12.4");
}

/// A site that cannot be identified, such as one behind single sign-on that
/// hides `serverInfo`, is no reason to stop: the checks that follow still run.
#[tokio::test]
async fn doctor_continues_when_the_site_cannot_be_identified() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(401).set_body_string(""))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["doctor", "--json"]);

    assert_eq!(output.status.code(), Some(exit_codes::AUTH_ERROR));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let detail = doctor_check(&result, "deployment")["detail"]
        .as_str()
        .unwrap();
    assert!(detail.starts_with("not identified ("), "{detail}");
    assert_eq!(doctor_check(&result, "authentication")["ok"], false);
}

/// The doctor check with this name, failing the test when it is absent.
fn doctor_check<'a>(result: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    result["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["name"] == name)
        .unwrap_or_else(|| panic!("no `{name}` check in {result}"))
}

#[tokio::test]
async fn doctor_turns_an_auth_endpoint_404_into_actionable_diagnostics() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(404).set_body_string("resource not found"))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["doctor", "--json"]);
    assert_eq!(output.status.code(), Some(exit_codes::NOT_FOUND));

    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], false);
    assert!(
        doctor_check(&result, "authentication")["detail"]
            .as_str()
            .unwrap()
            .contains("Confirm the site is active")
    );

    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "not_found");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("REST API v3")
    );
}

#[tokio::test]
async fn issues_update_dispatch_assignee_me_calls_myself_then_puts_account_id() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accountId": "abc-self-123",
            "displayName": "Test User",
            "emailAddress": "test@example.com",
        })))
        .expect(1)
        .mount(&server)
        .await;

    Mock::given(method("PUT"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .and(body_partial_json(serde_json::json!({
            "fields": { "assignee": { "accountId": "abc-self-123" } }
        })))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["issues", "update", "PROJ-1", "--assignee", "me"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn issues_update_dispatch_assignee_none_sends_null_in_single_put() {
    let server = MockServer::start().await;

    Mock::given(method("PUT"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .and(body_partial_json(serde_json::json!({
            "fields": { "assignee": null }
        })))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(
        &server,
        &["issues", "update", "PROJ-1", "--assignee", "none"],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn issues_update_dispatch_fix_versions_none_sends_empty_array() {
    let server = MockServer::start().await;

    Mock::given(method("PUT"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .and(body_partial_json(serde_json::json!({
            "fields": { "fixVersions": [] }
        })))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(
        &server,
        &["issues", "update", "PROJ-1", "--fix-versions", "none"],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn issues_update_dispatch_labels_passthrough() {
    let server = MockServer::start().await;

    Mock::given(method("PUT"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .and(body_partial_json(serde_json::json!({
            "fields": { "labels": ["backend", "urgent"] }
        })))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(
        &server,
        &[
            "issues", "update", "PROJ-1", "--labels", "backend", "--labels", "urgent",
        ],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn issues_update_dispatch_combined_flags_send_one_put() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accountId": "abc-self-123",
            "displayName": "Test User",
            "emailAddress": "test@example.com",
        })))
        .expect(1)
        .mount(&server)
        .await;

    Mock::given(method("PUT"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .and(body_partial_json(serde_json::json!({
            "fields": {
                "summary": "Updated summary",
                "fixVersions": [{ "name": "1.2.0" }],
                "labels": ["backend"],
                "assignee": { "accountId": "abc-self-123" }
            }
        })))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(
        &server,
        &[
            "issues",
            "update",
            "PROJ-1",
            "--summary",
            "Updated summary",
            "--fix-versions",
            "1.2.0",
            "--labels",
            "backend",
            "--assignee",
            "me",
        ],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Verify that `jira schema` output validates against the vendored clispec v0.3
/// JSON Schema. This catches regressions where required fields are dropped or
/// the schema structure diverges from the spec.
#[test]
fn schema_output_validates_against_clispec_v0_3() {
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir).args(["schema"]).output().unwrap();

    assert!(
        output.status.success(),
        "jira schema failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let schema_output: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("jira schema must emit valid JSON");

    let meta_schema_str = include_str!("fixtures/clispec-v0.3.json");
    let meta_schema: serde_json::Value = serde_json::from_str(meta_schema_str)
        .expect("bundled clispec v0.3 schema must be valid JSON");

    let validator = jsonschema::validator_for(&meta_schema)
        .expect("clispec v0.3 JSON Schema must be compilable");

    let errors: Vec<String> = validator
        .iter_errors(&schema_output)
        .map(|e| format!("{e}"))
        .collect();

    assert!(
        errors.is_empty(),
        "jira schema output failed clispec v0.3 validation:\n{}",
        errors.join("\n")
    );
}

#[test]
fn schema_can_describe_one_command_without_returning_the_full_tree() {
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir)
        .args(["schema", "--command", "jira issues list"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let schema: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(schema["cli"], "jira");
    assert_eq!(schema["name"], "issues list");
    assert_eq!(schema["clispec"], "0.3");
    assert!(
        schema["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg["name"] == "--project")
    );
    assert!(schema["global_args"].is_array());
    assert!(schema["errors"].is_array());
    assert!(
        schema.get("commands").is_none(),
        "compact schema must omit the full command tree"
    );
}

#[test]
fn schema_command_lookup_has_an_actionable_not_found_error() {
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir)
        .args(["schema", "--command", "issues frobnicate"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::NOT_FOUND));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "not_found");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("jira schema")
    );
}

/// Verify that `jira issues list --help` mentions `--fields`, satisfying
/// Principle 6 (Bounded Output) of the CLI Spec.
#[test]
fn issues_list_help_mentions_fields_flag() {
    let output = jira_cmd(&TempDir::new().unwrap())
        .args(["issues", "list", "--help"])
        .output()
        .unwrap();

    let help = String::from_utf8_lossy(&output.stdout);
    assert!(
        help.contains("--fields"),
        "issues list --help must mention --fields; got:\n{help}"
    );
}

/// Verify that unrecognized subcommands emit a structured error envelope on
/// stderr (Principle 1: Structured Output), so agents can branch on `kind`
/// without parsing prose.
#[test]
fn unrecognized_subcommand_emits_error_envelope() {
    let output = jira_cmd(&TempDir::new().unwrap())
        .args(["__no_such_subcommand__"])
        .output()
        .unwrap();

    assert!(!output.status.success());

    let stderr = String::from_utf8_lossy(&output.stderr);
    let envelope = error_envelope(&stderr);

    assert_eq!(envelope["error"]["kind"], "invalid_input");
    // Clap's suggestion is the most useful part of a usage error, so routing the
    // error through the envelope has to carry it rather than drop it.
    let message = envelope["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("__no_such_subcommand__"),
        "envelope must carry clap's own message; got: {message}"
    );
}

/// `--help` and `--version` are clap "errors" that exit 0. Successful output
/// must not carry an error envelope, or an agent that treats any envelope on
/// stderr as a failure reads a working `--help` as a broken one.
#[test]
fn help_is_success_output_with_a_silent_stderr() {
    let output = jira_cmd(&TempDir::new().unwrap())
        .arg("--help")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::SUCCESS));
    assert!(
        output.stderr.is_empty(),
        "--help must not write to stderr, got:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Usage:"), "help goes to stdout: {stdout}");
}

#[test]
fn version_is_success_output_with_a_silent_stderr() {
    let output = jira_cmd(&TempDir::new().unwrap())
        .arg("--version")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::SUCCESS));
    assert!(
        output.stderr.is_empty(),
        "--version must not write to stderr, got:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("jira "));

    let alias = jira_cmd(&TempDir::new().unwrap())
        .arg("version")
        .output()
        .unwrap();
    assert!(alias.status.success());
    assert!(alias.stderr.is_empty());
    assert_eq!(alias.stdout, output.stdout);
}

/// The whole of stderr is the envelope in machine mode. Emitting a prose line
/// beside it makes `2>&1 | jq` fail on the prose, which is the whole reason an
/// agent has a structured envelope to read.
#[test]
fn machine_mode_stderr_is_only_the_envelope() {
    let dir = TempDir::new().unwrap();

    let output = jira_cmd(&dir)
        .args(["--json", "issues", "show", "PROJ-1"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    let stderr = String::from_utf8(output.stderr).unwrap();
    let envelope = error_envelope(&stderr);
    assert_eq!(envelope["error"]["kind"], "invalid_input");
    assert!(
        !stderr.contains("Error:"),
        "the prose rendering must not accompany the envelope, got:\n{stderr}"
    );
}

/// The mirror image: a human asking for text gets prose, not a JSON blob.
#[test]
fn text_mode_stderr_is_only_prose() {
    let dir = TempDir::new().unwrap();

    let output = jira_cmd(&dir)
        .args(["-o", "text", "issues", "show", "PROJ-1"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("No Jira host configured"),
        "text mode explains the failure in prose, got:\n{stderr}"
    );
    assert!(
        !stderr.contains("\"error\""),
        "text mode must not emit the JSON envelope, got:\n{stderr}"
    );
}

/// A usage error in text mode keeps clap's own rendering, including its
/// suggestion, rather than being replaced by JSON.
#[test]
fn text_mode_usage_error_keeps_clap_prose() {
    let output = jira_cmd(&TempDir::new().unwrap())
        .args(["-o", "text", "__no_such_subcommand__"])
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unrecognized subcommand"), "got:\n{stderr}");
    assert!(
        !stderr.contains("\"error\""),
        "text mode must not emit the JSON envelope, got:\n{stderr}"
    );
}

/// Refusing an unconfirmed destructive bulk operation is its own failure mode:
/// the command line was well formed and re-running it with `--yes` succeeds,
/// which is a different recovery from fixing malformed input. The schema has
/// declared this kind since v0.3; this asserts the binary can actually emit it.
#[test]
fn bulk_transition_without_yes_reports_confirmation_required() {
    let dir = TempDir::new().unwrap();
    write_config(dir.path(), config_fixture()).unwrap();

    // stdin is a pipe under `output()`, so the confirmation cannot be prompted
    // for and the command must refuse instead of proceeding.
    let output = jira_cmd(&dir)
        .args([
            "--json",
            "issues",
            "bulk-transition",
            "--jql",
            "project = TST",
            "--to",
            "Done",
        ])
        .output()
        .unwrap();

    let stderr = String::from_utf8(output.stderr).unwrap();
    let envelope = error_envelope(&stderr);
    assert_eq!(
        envelope["error"]["kind"], "confirmation_required",
        "refusing for want of --yes is not a malformed-input error"
    );
    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
}

// ── Attachment commands: CLI surface ─────────────────────────────────────────

/// Same as `run_jira_against`, but with `JIRA_READ_ONLY` set, to exercise the
/// read-only write guard against a real subprocess.
fn run_jira_against_read_only(server: &MockServer, args: &[&str]) -> std::process::Output {
    let dir = TempDir::new().unwrap();
    jira_cmd(&dir)
        .args(args)
        .env("JIRA_HOST", server.uri())
        .env("JIRA_EMAIL", "test@example.com")
        .env("JIRA_TOKEN", "test-token")
        .env("JIRA_READ_ONLY", "1")
        .output()
        .unwrap()
}

/// One attachment as Jira reports it, with every optional field present.
fn attachment_json(id: &str, filename: &str, size: u64) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "filename": filename,
        "author": { "displayName": "Alice", "accountId": "abc123" },
        "created": "2024-01-15T10:00:00.000Z",
        "size": size,
        "mimeType": "application/pdf",
    })
}

/// An issue response carrying `attachments` in its `attachment` field.
fn issue_with_attachments(attachments: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "fields": { "attachment": attachments } })
}

/// The declaration `jira schema` emits for `command`.
fn schema_command(command: &str) -> serde_json::Value {
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir).args(["schema"]).output().unwrap();
    assert!(output.status.success());
    let schema: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    schema["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == command)
        .unwrap_or_else(|| panic!("schema must declare command '{command}'"))
        .clone()
}

/// The repo treats `jira schema`'s declared `output_fields` as the contract for
/// what a command's JSON output looks like. Assert that the keys of `actual`,
/// plus `extra` (fields the command emits outside that object), are exactly the
/// fields declared for `command`.
///
/// A field declared `optional` may be absent, since that is what the declaration
/// promises. Everything else is checked both ways: an undeclared key is an
/// undocumented contract and a missing declared key is a broken one.
///
/// Nested objects are checked to the same standard, recursively, wherever the
/// declaration carries its own `fields`. Without that, a declared `assignee`
/// could name any keys it liked one level down and nothing would notice, which
/// is the same defect this helper exists to catch at the top level.
fn assert_json_keys_match_schema(command: &str, actual: &serde_json::Value, extra: &[&str]) {
    let schema = schema_command(command);
    let fields = schema["output_fields"].as_array().unwrap();
    assert_fields_match(command, fields, actual, extra);
}

/// `path` is the dotted location inside the command's output, starting as the
/// command name, so a failure says which nested object is wrong rather than
/// leaving the reader to guess which level broke.
fn assert_fields_match(
    path: &str,
    fields: &[serde_json::Value],
    actual: &serde_json::Value,
    extra: &[&str],
) {
    let declared: std::collections::BTreeSet<&str> =
        fields.iter().map(|f| f["name"].as_str().unwrap()).collect();
    let required: std::collections::BTreeSet<&str> = fields
        .iter()
        .filter(|f| f["optional"] != serde_json::Value::Bool(true))
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    let mut emitted: std::collections::BTreeSet<&str> = actual
        .as_object()
        .unwrap_or_else(|| panic!("{path} must be a JSON object; got: {actual}"))
        .keys()
        .map(String::as_str)
        .collect();
    emitted.extend(extra.iter().copied());

    let undeclared: Vec<&str> = emitted.difference(&declared).copied().collect();
    assert!(
        undeclared.is_empty(),
        "{path} emits {undeclared:?}, which `jira schema` does not declare"
    );
    let missing: Vec<&str> = required.difference(&emitted).copied().collect();
    assert!(
        missing.is_empty(),
        "`jira schema` declares {missing:?} for {path}, which it does not emit \
         (mark the field `optional` if it is genuinely conditional)"
    );

    for field in fields {
        let nested = field["fields"]
            .as_array()
            .or_else(|| field["items"]["fields"].as_array());
        let Some(nested) = nested else {
            continue;
        };
        let name = field["name"].as_str().unwrap();
        let value = &actual[name];
        // Absent or null is the declaration's business, already checked above.
        if value.is_null() {
            continue;
        }
        let child = format!("{path}.{name}");
        match field["type"].as_str() {
            Some("array") if field["items"]["type"] == "object" => {
                let items = value
                    .as_array()
                    .unwrap_or_else(|| panic!("{child} is declared object[]; got: {value}"));
                for (i, item) in items.iter().enumerate() {
                    assert_fields_match(&format!("{child}[{i}]"), nested, item, &[]);
                }
            }
            _ => assert_fields_match(&child, nested, value, &[]),
        }
    }
}

/// Verify that `jira issues attach --help` documents the flag used to select
/// files, satisfying the same "surface is discoverable via --help" bar as
/// other mutating commands (e.g. `issues list --help` mentions `--fields`).
#[test]
fn issues_attach_help_mentions_file_flag() {
    let output = jira_cmd(&TempDir::new().unwrap())
        .args(["issues", "attach", "--help"])
        .output()
        .unwrap();

    let help = String::from_utf8_lossy(&output.stdout);
    assert!(
        help.contains("--file"),
        "issues attach --help must mention --file; got:\n{help}"
    );
}

#[tokio::test]
async fn issues_attach_missing_required_file_flag_is_rejected() {
    let server = MockServer::start().await;

    let output = run_jira_against(&server, &["issues", "attach", "PROJ-1"]);
    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--file"),
        "missing required --file must be reported; got:\n{stderr}"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn attachment_read_commands_are_allowed_in_read_only_mode() {
    let server = MockServer::start().await;
    let dest = TempDir::new().unwrap();

    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(issue_with_attachments(serde_json::json!([]))),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/attachment/10001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(attachment_json(
            "10001",
            "report.pdf",
            4,
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/attachment/content/10001"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"data".to_vec()))
        .mount(&server)
        .await;

    for args in [
        &["issues", "attachments", "PROJ-1"][..],
        &[
            "issues",
            "download-attachment",
            "10001",
            "--dir",
            dest.path().to_str().unwrap(),
        ][..],
    ] {
        let output = run_jira_against_read_only(&server, args);
        assert!(
            output.status.success(),
            "args: {args:?}, stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// `jira schema` declares `author` as `type: "string"`, matching how
/// `issues comment` and `issues log-work` render an author as a plain display
/// name, so the emitted value is pinned to that declared type too.
#[tokio::test]
async fn issues_attachments_json_output_matches_schema_contract() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(issue_with_attachments(serde_json::json!([
                attachment_json("10001", "report.pdf", 2048)
            ]))),
        )
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["issues", "attachments", "PROJ-1"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("issues attachments", &json["attachments"][0], &[]);

    let schema = schema_command("issues attachments");
    let author = schema["output_fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "author")
        .unwrap();
    assert_eq!(author["type"], "string");
    assert!(
        json["attachments"][0]["author"].is_string(),
        "schema declares 'author' as type string but the actual value is: {}",
        json["attachments"][0]["author"]
    );
}

#[tokio::test]
async fn issues_attach_json_field_names_match_schema_contract() {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let file_path = dir.path().join("diagram.png");
    std::fs::write(&file_path, b"png-bytes").unwrap();

    Mock::given(method("POST"))
        .and(path("/rest/api/3/issue/PROJ-1/attachments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            attachment_json("10005", "diagram.png", 9)
        ])))
        .mount(&server)
        .await;

    let output = run_jira_against(
        &server,
        &[
            "issues",
            "attach",
            "PROJ-1",
            "--file",
            file_path.to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    // `issue` sits next to `attachments`, not inside an attachment object.
    assert_json_keys_match_schema("issues attach", &json["attachments"][0], &["issue"]);
}

#[tokio::test]
async fn issues_download_attachment_json_field_names_match_schema_contract() {
    let server = MockServer::start().await;
    let dest = TempDir::new().unwrap();

    Mock::given(method("GET"))
        .and(path("/rest/api/3/attachment/10001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(attachment_json(
            "10001",
            "report.pdf",
            4,
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/attachment/content/10001"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"data".to_vec()))
        .mount(&server)
        .await;

    let output = run_jira_against(
        &server,
        &[
            "issues",
            "download-attachment",
            "10001",
            "--dir",
            dest.path().to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("issues download-attachment", &json, &[]);
}

#[tokio::test]
async fn issues_delete_attachment_json_field_names_match_schema_contract() {
    let server = MockServer::start().await;

    Mock::given(method("DELETE"))
        .and(path("/rest/api/3/attachment/10001"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["issues", "delete-attachment", "10001", "--yes"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("issues delete-attachment", &json, &[]);
}

/// A user-supplied attachment id that isn't numeric must be rejected as an
/// input error before any request reaches Jira. `download-attachment` is used
/// (rather than a mutating command) so the exit code can only come from id
/// validation, not the read-only write guard.
#[tokio::test]
async fn issues_download_attachment_with_non_numeric_id_is_rejected_before_any_request() {
    let server = MockServer::start().await;

    let output = run_jira_against(&server, &["issues", "download-attachment", "not-a-number"]);
    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("not-a-number"), "stderr: {stderr}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

/// An existing target file makes `download-attachment` exit with code 7 and
/// an error envelope of kind `conflict` naming the path, and nothing is
/// printed to stdout. Only the metadata request is expected to reach the
/// server - the content endpoint must not be hit once the local file check
/// refuses the download.
#[tokio::test]
async fn issues_download_attachment_without_force_exits_conflict_and_reports_kind() {
    let server = MockServer::start().await;
    let dest = TempDir::new().unwrap();
    let target = dest.path().join("report.pdf");
    std::fs::write(&target, b"original bytes").unwrap();

    Mock::given(method("GET"))
        .and(path("/rest/api/3/attachment/10001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(attachment_json(
            "10001",
            "report.pdf",
            4,
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/attachment/content/10001"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"data".to_vec()))
        .expect(0)
        .mount(&server)
        .await;

    let output = run_jira_against(
        &server,
        &[
            "issues",
            "download-attachment",
            "10001",
            "--dir",
            dest.path().to_str().unwrap(),
        ],
    );

    assert_eq!(output.status.code(), Some(exit_codes::CONFLICT));
    assert!(
        output.stdout.is_empty(),
        "stdout must stay clean on refusal; got: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    let last_line = stderr
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .expect("stderr must not be empty");
    let envelope: serde_json::Value = serde_json::from_str(last_line)
        .unwrap_or_else(|_| panic!("last stderr line must be a JSON error envelope: {last_line}"));
    assert_eq!(envelope["error"]["kind"], "conflict");
    let message = envelope["error"]["message"].as_str().unwrap();
    assert!(
        message.contains(&target.display().to_string()),
        "conflict message must name the path; got: {message}"
    );

    assert_eq!(std::fs::read(&target).unwrap(), b"original bytes");
}

/// `--force` overwrites an existing target file reached through the CLI.
#[tokio::test]
async fn issues_download_attachment_force_overwrites_via_cli() {
    let server = MockServer::start().await;
    let dest = TempDir::new().unwrap();
    let target = dest.path().join("report.pdf");
    std::fs::write(&target, b"original bytes").unwrap();

    Mock::given(method("GET"))
        .and(path("/rest/api/3/attachment/10001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(attachment_json(
            "10001",
            "report.pdf",
            4,
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/attachment/content/10001"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"new data".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(
        &server,
        &[
            "issues",
            "download-attachment",
            "10001",
            "--dir",
            dest.path().to_str().unwrap(),
            "--force",
        ],
    );

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"new data");
}

#[tokio::test]
async fn issues_attachments_text_table_renders_sizes_at_unit_boundaries() {
    let cases = [
        (1023u64, "1023 B"),
        (1024, "1.0 KB"),
        (1024 * 1024, "1.0 MB"),
        (1024 * 1024 * 1024, "1.0 GB"),
    ];

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(issue_with_attachments(
                cases
                    .iter()
                    .enumerate()
                    .map(|(i, (size, _))| attachment_json(&i.to_string(), "f.bin", *size))
                    .collect(),
            )),
        )
        .mount(&server)
        .await;

    let output = run_jira_against(
        &server,
        &["issues", "attachments", "PROJ-1", "--output", "text"],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    for (size, rendered) in cases {
        assert!(
            stdout.contains(rendered),
            "{size} bytes must render as {rendered:?}; stdout:\n{stdout}"
        );
    }
}

#[tokio::test]
async fn issues_attachments_degrades_absent_author_and_mime_type() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(issue_with_attachments(serde_json::json!([{
                "id": "10001",
                "filename": "notes.txt",
                "created": "2024-01-15T10:00:00.000Z",
                "size": 10,
            }]))),
        )
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["issues", "attachments", "PROJ-1"]);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let attachment = &json["attachments"][0];
    assert!(
        attachment["mimeType"].is_null(),
        "mimeType must stay null when Jira omits it, got: {}",
        attachment["mimeType"]
    );
    assert!(
        attachment["author"].is_null(),
        "author must stay null when Jira omits it, so an unattributed upload is \
         distinguishable from a user whose display name is literally '-'; got: {}",
        attachment["author"]
    );

    let output = run_jira_against(
        &server,
        &["issues", "attachments", "PROJ-1", "--output", "text"],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let row = stdout
        .lines()
        .find(|line| line.contains("notes.txt"))
        .unwrap_or_else(|| panic!("attachment row must be present, got:\n{stdout}"));
    // Columns are: ID, Filename, Size (two tokens: number + unit), Type, Author, Created.
    let cells: Vec<&str> = row.split_whitespace().collect();
    assert_eq!(
        cells.get(4),
        Some(&"-"),
        "Type column must show '-' when mimeType is absent; row: {row}"
    );
    assert_eq!(
        cells.get(5),
        Some(&"-"),
        "Author column must show '-' when author is absent; row: {row}"
    );
}

// ── schema conformance: what the binary prints vs what `jira schema` declares ──

/// A Cloud field catalog holding Jira Software's estimate field, which
/// `full_issue` sets.
fn story_points_catalog() -> serde_json::Value {
    serde_json::json!([{
        "id": "customfield_10016", "name": "Story point estimate", "custom": true,
        "schema": {"type": "number", "custom": "com.pyxis.greenhopper.jira:jsw-story-points"}
    }])
}

/// A `/search/jql` page carrying one issue.
fn search_page(issue: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "issues": [issue], "isLast": true })
}

/// A fully populated issue: every optional field Jira can return is present, so
/// a key missing from the output is a defect rather than absent source data.
fn full_issue() -> serde_json::Value {
    serde_json::json!({
        "id": "10001",
        "key": "PROJ-1",
        "self": "https://test.atlassian.net/rest/api/3/issue/PROJ-1",
        "fields": {
            "summary": "A summary",
            "status": { "name": "To Do" },
            "assignee": { "displayName": "Alice", "accountId": "abc123" },
            "reporter": { "displayName": "Bob", "accountId": "def456" },
            "priority": { "name": "Medium" },
            "issuetype": { "name": "Bug" },
            "customfield_10016": 5,
            "parent": {
                "id": "10000",
                "key": "PROJ-100",
                "fields": {
                    "summary": "An epic",
                    "status": { "name": "In Progress" },
                    "issuetype": { "name": "Epic", "hierarchyLevel": 1 }
                }
            },
            "description": {
                "type": "doc", "version": 1,
                "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Body"}]}]
            },
            "labels": ["backend"],
            "components": [{ "id": "1", "name": "api", "description": "API" }],
            "fixVersions": [{ "id": "2", "name": "1.0" }],
            "versions": [{ "id": "3", "name": "0.9" }],
            "created": "2024-01-15T10:00:00.000Z",
            "updated": "2024-01-20T15:30:00.000Z",
            "resolution": { "id": "10000", "name": "Done" },
            "resolutiondate": "2024-01-20T15:30:00.000Z",
            "comment": {
                "comments": [{
                    "id": "10100",
                    "author": { "displayName": "Alice", "accountId": "abc123" },
                    "body": { "type": "doc", "version": 1, "content": [] },
                    "created": "2024-01-21T09:00:00.000Z",
                    "updated": "2024-01-21T09:05:00.000Z"
                }],
                "total": 1
            },
            "issuelinks": [{
                "id": "20001",
                "type": { "id": "10", "name": "Blocks", "inward": "is blocked by", "outward": "blocks" },
                "outwardIssue": { "key": "PROJ-2", "fields": { "summary": "Other", "status": { "name": "Done" } } }
            }]
        }
    })
}

/// An issue with every optional field omitted, which is what Jira returns for an
/// unassigned issue in a project that does not use priorities.
fn bare_issue() -> serde_json::Value {
    serde_json::json!({
        "id": "10002",
        "key": "PROJ-2",
        "fields": {
            "summary": "A summary",
            "status": { "name": "To Do" },
            "issuetype": { "name": "Task" }
        }
    })
}

/// `issues list`, `issues mine` and `search` all render issues through the same
/// function, so one wrong declaration is three wrong contracts.
#[tokio::test]
async fn issue_summary_commands_emit_exactly_the_fields_they_declare() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/rest/api/3/search/jql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(search_page(full_issue())))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/field"))
        .respond_with(ResponseTemplate::new(200).set_body_json(story_points_catalog()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accountId": "abc123", "displayName": "Alice"
        })))
        .mount(&server)
        .await;

    for (command, args) in [
        ("issues list", &["issues", "list", "--json"][..]),
        ("issues mine", &["issues", "mine", "--json"][..]),
        ("search", &["search", "project = PROJ", "--json"][..]),
    ] {
        let output = run_jira_against(&server, args);
        assert!(
            output.status.success(),
            "{command} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_json_keys_match_schema(command, &json["items"][0], &[]);
        // Optional in the schema, so present only because the site has the field.
        assert_eq!(json["items"][0]["storyPoints"], 5, "{command}");
        assert_eq!(json["items"][0]["resolution"], "Done", "{command}");
        assert_eq!(
            json["items"][0]["resolved"], "2024-01-20T15:30:00.000Z",
            "{command}"
        );
    }

    // Jira returns only the fields a search names, so each one reported has to
    // be requested.
    for request in server.received_requests().await.unwrap() {
        if request.url.path() != "/rest/api/3/search/jql" {
            continue;
        }
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let fields = body["fields"].as_array().unwrap();
        for name in ["resolution", "resolutiondate"] {
            assert!(fields.iter().any(|f| f == name), "{name} not in {fields:?}");
        }
    }
}

#[tokio::test]
async fn issues_show_emits_exactly_the_fields_it_declares() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/field"))
        .respond_with(ResponseTemplate::new(200).set_body_json(story_points_catalog()))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(full_issue()))
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["issues", "show", "PROJ-1", "--json"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("issues show", &json, &[]);
    assert_eq!(json["storyPoints"], 5);
    assert_eq!(json["resolution"], "Done");
    assert_eq!(json["resolved"], "2024-01-20T15:30:00.000Z");

    let requests = server.received_requests().await.unwrap();
    let read = requests
        .iter()
        .find(|r| r.url.path() == "/rest/api/3/issue/PROJ-1")
        .unwrap();
    let (_, fields) = read.url.query_pairs().find(|(k, _)| k == "fields").unwrap();
    let fields: Vec<&str> = fields.split(',').collect();
    for name in ["resolution", "resolutiondate"] {
        assert!(fields.contains(&name), "{name} not in {fields:?}");
    }

    let output = run_jira_against(&server, &["issues", "show", "PROJ-1", "--output", "text"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("  Resolution: Done\n"), "{stdout}");
    assert!(stdout.contains("  Resolved:   2024-01-20\n"), "{stdout}");
}

#[tokio::test]
async fn issues_show_renders_wiki_markup_unless_raw() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/2/field"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&server)
        .await;
    let mut issue = full_issue();
    issue["fields"]["description"] =
        serde_json::json!("h2. Plan\r\n* *bold* step\r\n||k||v||\r\n|a|b|");
    Mock::given(method("GET"))
        .and(path("/rest/api/2/issue/PROJ-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue))
        .mount(&server)
        .await;
    let show = |extra: &[&str]| {
        let dir = TempDir::new().unwrap();
        let mut cmd = jira_cmd(&dir);
        cmd.args(["-o", "text", "issues", "show", "PROJ-1"])
            .args(extra)
            .env("JIRA_HOST", server.uri())
            .env("JIRA_EMAIL", "test@example.com")
            .env("JIRA_TOKEN", "test-token")
            .env("JIRA_API_VERSION", "2");
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };

    let rendered = show(&[]);
    assert!(rendered.contains("Plan\n"), "{rendered}");
    assert!(rendered.contains("• bold step"), "{rendered}");
    assert!(rendered.contains("│ a "), "{rendered}");
    assert!(!rendered.contains("h2."), "{rendered}");

    let raw = show(&["--raw-markup"]);
    assert!(raw.contains("h2. Plan"), "{raw}");
    assert!(raw.contains("||k||v||"), "{raw}");
}

#[tokio::test]
async fn wiki_issue_show_comments_respect_columns() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/2/field"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&server)
        .await;
    let mut issue = full_issue();
    issue["fields"]["comment"]["comments"][0]["body"] =
        serde_json::json!("wrapcheck each line should fit inside forty columns");
    Mock::given(method("GET"))
        .and(path("/rest/api/2/issue/PROJ-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue))
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir)
        .args(["-o", "text", "issues", "show", "PROJ-1"])
        .env("COLUMNS", "40")
        .env("JIRA_HOST", server.uri())
        .env("JIRA_EMAIL", "test@example.com")
        .env("JIRA_TOKEN", "test-token")
        .env("JIRA_API_VERSION", "2")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let first_line = stdout
        .lines()
        .find(|line| line.contains("wrapcheck"))
        .unwrap();
    assert_eq!(first_line, "    wrapcheck each line should fit");
}

#[tokio::test]
async fn issues_show_reads_current_and_historical_sprints_by_schema() {
    for legacy in [false, true] {
        let server = MockServer::start().await;
        let api = if legacy { 2 } else { 3 };
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/{api}/field")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"id":"customfield_10007","name":"Renamed iteration","schema":{"type":"array","custom":"com.pyxis.greenhopper.jira:gh-sprint"}},
                {"id":"customfield_10008","name":"Sprint","schema":{"type":"string","custom":"unrelated"}}
            ])))
            .mount(&server).await;
        let mut issue = full_issue();
        issue["fields"]["customfield_10007"] = if legacy {
            serde_json::json!([
                "com.atlassian.greenhopper.service.sprint.Sprint@abc[id=5,rapidViewId=1,state=CLOSED,name=Old sprint,goal=,startDate=<null>]",
                "com.atlassian.greenhopper.service.sprint.Sprint@def[id=8,rapidViewId=1,state=ACTIVE,name=Current sprint,goal=,startDate=<null>]"
            ])
        } else {
            serde_json::json!([
                {"id":5,"name":"Old sprint","state":"closed"},
                {"id":8,"name":"Current sprint","state":"active"}
            ])
        };
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/{api}/issue/PROJ-1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(issue))
            .mount(&server)
            .await;
        let dir = TempDir::new().unwrap();
        let mut cmd = jira_cmd(&dir);
        cmd.args(["issues", "show", "PROJ-1", "--json"])
            .env("JIRA_HOST", server.uri())
            .env("JIRA_EMAIL", "test@example.com")
            .env("JIRA_TOKEN", "test-token")
            .env("JIRA_API_VERSION", api.to_string());
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            json["sprint"],
            serde_json::json!({"id":8,"name":"Current sprint","state":"active"})
        );
        assert_eq!(json["sprints"].as_array().unwrap().len(), 2);
        assert_json_keys_match_schema("issues show", &json, &[]);
        let mut text_cmd = jira_cmd(&dir);
        text_cmd
            .args(["issues", "show", "PROJ-1", "--output", "text"])
            .env("JIRA_HOST", server.uri())
            .env("JIRA_EMAIL", "test@example.com")
            .env("JIRA_TOKEN", "test-token")
            .env("JIRA_API_VERSION", api.to_string());
        let text_output = text_cmd.output().unwrap();
        assert!(text_output.status.success());
        let display = String::from_utf8_lossy(&text_output.stdout);
        assert!(
            display.contains("Sprint:     Current sprint (8, active)"),
            "{display}"
        );
        assert!(
            display.contains("Past Sprints: Old sprint (5)"),
            "{display}"
        );
        let requests = server.received_requests().await.unwrap();
        let issue_request = requests
            .iter()
            .find(|r| r.url.path().ends_with("/issue/PROJ-1"))
            .unwrap();
        assert!(
            issue_request
                .url
                .query()
                .unwrap()
                .contains("customfield_10007")
        );
        assert!(
            !issue_request
                .url
                .query()
                .unwrap()
                .contains("customfield_10008")
        );
    }
}

#[tokio::test]
async fn issues_show_remains_readable_when_field_discovery_fails() {
    for api in [2, 3] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/{api}/field")))
            .respond_with(ResponseTemplate::new(403).set_body_string("Field catalog restricted"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/{api}/issue/PROJ-1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(full_issue()))
            .mount(&server)
            .await;
        let dir = TempDir::new().unwrap();
        let mut cmd = jira_cmd(&dir);
        cmd.args(["issues", "show", "PROJ-1", "--json"])
            .env("JIRA_HOST", server.uri())
            .env("JIRA_EMAIL", "test@example.com")
            .env("JIRA_TOKEN", "test-token")
            .env("JIRA_API_VERSION", api.to_string());
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let detail: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(detail["key"], "PROJ-1");
        assert_eq!(detail["sprints"], serde_json::json!([]));
        assert!(
            detail["warnings"][0]
                .as_str()
                .unwrap()
                .contains("field discovery failed")
        );
        assert_json_keys_match_schema("issues show", &detail, &[]);
        let field_requests = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path().ends_with("/field"))
            .count();
        assert_eq!(field_requests, 1, "a failed lookup must not be repeated");
    }
}

#[tokio::test]
async fn issues_log_work_emits_exactly_the_fields_it_declares() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/rest/api/3/issue/PROJ-1/worklog"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "id": "30001",
            "author": { "displayName": "Alice", "accountId": "abc123" },
            "timeSpent": "1h 30m",
            "timeSpentSeconds": 5400,
            "started": "2024-01-15T10:00:00.000+0000",
            "created": "2024-01-15T10:01:00.000+0000"
        })))
        .mount(&server)
        .await;

    let output = run_jira_against(
        &server,
        &["issues", "log-work", "PROJ-1", "--time", "1h 30m", "--json"],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("issues log-work", &json, &[]);
}

/// The bulk commands report a count an agent uses to decide whether to retry, so
/// the key that count lives under has to be the one the schema names.
#[tokio::test]
async fn bulk_commands_emit_exactly_the_fields_they_declare() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/rest/api/3/search/jql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(search_page(full_issue())))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-1/transitions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "transitions": [{ "id": "31", "name": "Done", "to": { "name": "Done" } }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/rest/api/3/issue/PROJ-1/transitions"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/rest/api/3/issue/PROJ-1/assignee"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    for (command, args) in [
        (
            "issues bulk-transition",
            &[
                "issues",
                "bulk-transition",
                "--jql",
                "project = PROJ",
                "--to",
                "Done",
                "--yes",
                "--json",
            ][..],
        ),
        (
            "issues bulk-assign",
            &[
                "issues",
                "bulk-assign",
                "--jql",
                "project = PROJ",
                "--assignee",
                "abc123",
                "--yes",
                "--json",
            ][..],
        ),
    ] {
        let output = run_jira_against(&server, args);
        assert!(
            output.status.success(),
            "{command} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_json_keys_match_schema(command, &json, &[]);
    }
}

#[tokio::test]
async fn projects_versions_emits_exactly_the_fields_it_declares() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/project/PROJ/versions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "id": "10000",
                "name": "1.0",
                "description": "First release",
                "released": true,
                "archived": false,
                "releaseDate": "2024-02-01"
            }])),
        )
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["projects", "versions", "PROJ", "--json"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("projects versions", &json["versions"][0], &[]);
}

#[tokio::test]
async fn sprints_list_emits_exactly_the_fields_it_declares() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/agile/1.0/board"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "values": [{ "id": 1, "name": "Board One", "type": "scrum" }],
            "isLast": true,
            "total": 1
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/agile/1.0/board/1/sprint"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "values": [{
                "id": 5,
                "name": "Sprint 5",
                "state": "closed",
                "startDate": "2024-01-01T00:00:00.000Z",
                "endDate": "2024-01-14T00:00:00.000Z",
                "completeDate": "2024-01-14T18:00:00.000Z"
            }],
            "isLast": true
        })))
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["sprints", "list", "--json"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("sprints list", &json["sprints"][0], &[]);
}

/// `init` reaches no network, so it is asserted against the binary directly.
#[test]
fn init_emits_exactly_the_fields_it_declares() {
    for (command, args) in [
        ("init", &["init", "--json"][..]),
        ("config init", &["config", "init", "--json"][..]),
    ] {
        let dir = TempDir::new().unwrap();
        let output = jira_cmd(&dir).args(args).output().unwrap();
        assert!(output.status.success());

        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_json_keys_match_schema(command, &json, &[]);
    }
}

/// Assigning and unassigning are two branches of one command. If they emit
/// different keys, an agent has to know which branch ran to parse the result,
/// and only one of the two can match the schema.
#[tokio::test]
async fn issues_assign_emits_the_same_keys_whether_it_assigns_or_unassigns() {
    let server = MockServer::start().await;

    Mock::given(method("PUT"))
        .and(path("/rest/api/3/issue/PROJ-1/assignee"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let assigned = run_jira_against(
        &server,
        &[
            "issues",
            "assign",
            "PROJ-1",
            "--assignee",
            "abc123",
            "--json",
        ],
    );
    assert!(
        assigned.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&assigned.stderr)
    );
    let assigned: serde_json::Value = serde_json::from_slice(&assigned.stdout).unwrap();
    assert_json_keys_match_schema("issues assign", &assigned, &[]);
    assert_eq!(assigned["accountId"], "abc123");

    let unassigned = run_jira_against(
        &server,
        &["issues", "assign", "PROJ-1", "--assignee", "none", "--json"],
    );
    assert!(
        unassigned.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&unassigned.stderr)
    );
    let unassigned: serde_json::Value = serde_json::from_slice(&unassigned.stdout).unwrap();
    assert_json_keys_match_schema("issues assign", &unassigned, &[]);
    assert!(
        unassigned["accountId"].is_null(),
        "an unassigned issue is reported by a null accountId, got: {}",
        unassigned["accountId"]
    );
}

/// The table renders an absent assignee or priority as "-", which is the right
/// placeholder for a column and a lie in JSON: it is indistinguishable from a
/// user actually named "-", or from a priority literally called "-".
#[tokio::test]
async fn absent_issue_fields_are_null_in_json_and_dashes_only_in_the_table() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/field"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/rest/api/3/search/jql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(search_page(bare_issue())))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(bare_issue()))
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["issues", "list", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let item = &json["items"][0];
    assert!(
        item["assignee"].is_null(),
        "an unassigned issue must report a null assignee, got: {}",
        item["assignee"]
    );
    assert!(
        item["priority"].is_null(),
        "an issue with no priority must report null, got: {}",
        item["priority"]
    );
    for field in ["resolution", "resolved"] {
        assert!(
            item.get(field).is_some_and(serde_json::Value::is_null),
            "an unresolved issue must report a null {field}, got: {:?}",
            item.get(field)
        );
    }

    let output = run_jira_against(&server, &["issues", "show", "PROJ-2", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for field in [
        "assignee",
        "priority",
        "reporter",
        "description",
        "parent",
        "epic",
        "resolution",
        "resolved",
    ] {
        assert!(
            json.get(field).is_some_and(serde_json::Value::is_null),
            "issues show must report an absent {field} as null, got: {:?}",
            json.get(field)
        );
    }

    // Same data, table mode: "-" is correct here, and its presence proves the
    // JSON assertions above are not just testing an empty response.
    let output = run_jira_against(&server, &["issues", "show", "PROJ-2", "--output", "text"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Assignee:   -"),
        "table must still show a dash for an unassigned issue; got:\n{stdout}"
    );
    assert!(
        !stdout.contains("Parent:") && !stdout.contains("Epic:"),
        "an issue outside any hierarchy has no Parent or Epic line; got:\n{stdout}"
    );
    assert!(
        !stdout.contains("Resolution:") && !stdout.contains("Resolved:"),
        "an unresolved issue has no Resolution or Resolved line; got:\n{stdout}"
    );
}

/// `issues comments` renders the same comment shape `issues show` nests, so its
/// declaration has to describe the same keys.
#[tokio::test]
async fn issues_comments_emits_exactly_the_fields_it_declares() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(full_issue()))
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["issues", "comments", "PROJ-1", "--json"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("issues comments", &json["comments"][0], &[]);
}

/// A Cloud changelog page: two status moves around edits that are not status
/// moves, one of them to a custom field that shares the name.
fn changelog_page() -> serde_json::Value {
    serde_json::json!({
        "startAt": 0, "maxResults": 100, "total": 4, "isLast": true,
        "values": [
            {
                "id": "1", "created": "2024-01-16T09:00:00.000+0100",
                "author": { "displayName": "Alice", "accountId": "abc123" },
                "items": [
                    { "field": "assignee", "fieldtype": "jira", "fromString": null, "toString": "Alice" },
                    { "field": "status", "fieldtype": "jira", "fieldId": "status",
                      "from": "1", "fromString": "To Do", "to": "3", "toString": "In Progress" }
                ]
            },
            {
                "id": "2", "created": "2024-01-17T09:00:00.000+0100",
                "author": { "displayName": "Alice", "accountId": "abc123" },
                "items": [{ "field": "status", "fieldtype": "custom", "fieldId": "customfield_1",
                            "fromString": "Red", "toString": "Green" }]
            },
            {
                "id": "3", "created": "2024-01-18T09:00:00.000+0100",
                "author": { "displayName": "Alice", "accountId": "abc123" },
                "items": [{ "field": "labels", "fieldtype": "jira", "fromString": "", "toString": "backend" }]
            },
            {
                "id": "4", "created": "2024-01-20T15:30:00.000+0100",
                "items": [{ "field": "status", "fieldtype": "jira", "fieldId": "status",
                            "from": "3", "fromString": "In Progress", "to": "5", "toString": "Done" }]
            }
        ]
    })
}

#[tokio::test]
async fn issues_history_reports_only_status_moves_in_the_declared_shape() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-1/changelog"))
        .respond_with(ResponseTemplate::new(200).set_body_json(changelog_page()))
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["issues", "history", "PROJ-1", "--json"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "issue": "PROJ-1",
            "total": 2,
            "changes": [
                {
                    "at": "2024-01-16T09:00:00.000+0100",
                    "author": { "displayName": "Alice", "accountId": "abc123" },
                    "from": "To Do", "to": "In Progress"
                },
                {
                    "at": "2024-01-20T15:30:00.000+0100",
                    "author": null,
                    "from": "In Progress", "to": "Done"
                }
            ]
        })
    );
    for change in json["changes"].as_array().unwrap() {
        assert_json_keys_match_schema("issues history", change, &[]);
    }
    // The declared document schema covers the envelope too, and holds a
    // mistyped or renamed key to account.
    let schema = serde_json::from_slice::<serde_json::Value>(
        &run_jira_against(&server, &["schema", "--command", "issues history"]).stdout,
    )
    .unwrap();
    let validator = jsonschema::validator_for(&schema["stdout_schema"]).unwrap();
    assert!(validator.is_valid(&json), "{}", schema["stdout_schema"]);
    let mut renamed = json.clone();
    renamed["items"] = renamed["changes"].take();
    assert!(!validator.is_valid(&renamed));
    let mut mistyped = json.clone();
    mistyped["changes"][0]["at"] = serde_json::json!(5);
    assert!(!validator.is_valid(&mistyped));

    let output = run_jira_against(&server, &["issues", "history", "PROJ-1", "-o", "text"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("  2024-01-16 09:00 +0100  To Do -> In Progress  Alice\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("  2024-01-20 15:30 +0100  In Progress -> Done   -\n"),
        "{stdout}"
    );
}

/// `issues create` grows keys when `--parent` or `--sprint` is passed, which is
/// why they are declared `optional`. Both shapes are asserted, so neither the
/// bare form nor the enriched one can drift from the declaration.
#[tokio::test]
async fn issues_create_emits_exactly_the_fields_it_declares() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/rest/api/3/issue"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "id": "10001", "key": "PROJ-1",
            "self": "https://test.atlassian.net/rest/api/3/issue/10001"
        })))
        .mount(&server)
        .await;
    // A numeric --sprint is resolved by ID, so no board scan is involved.
    Mock::given(method("GET"))
        .and(path("/rest/agile/1.0/sprint/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 5, "name": "Sprint 5", "state": "active"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/rest/agile/1.0/sprint/5/issue"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "fields": { "issuetype": { "name": "Task" } }
        })))
        .mount(&server)
        .await;

    let bare = run_jira_against(
        &server,
        &[
            "issues",
            "create",
            "--project",
            "PROJ",
            "--type",
            "Task",
            "--summary",
            "S",
            "--json",
        ],
    );
    assert!(
        bare.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&bare.stderr)
    );
    let bare: serde_json::Value = serde_json::from_slice(&bare.stdout).unwrap();
    assert_json_keys_match_schema("issues create", &bare, &[]);
    for optional in ["parent", "sprintId", "sprintName"] {
        assert!(
            bare.get(optional).is_none(),
            "an unadorned create must not invent a {optional} key: {bare}"
        );
    }

    let enriched = run_jira_against(
        &server,
        &[
            "issues",
            "create",
            "--project",
            "PROJ",
            "--type",
            "Task",
            "--summary",
            "S",
            "--parent",
            "PROJ-9",
            "--sprint",
            "5",
            "--json",
        ],
    );
    assert!(
        enriched.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&enriched.stderr)
    );
    let enriched: serde_json::Value = serde_json::from_slice(&enriched.stdout).unwrap();
    assert_json_keys_match_schema("issues create", &enriched, &[]);
    // Without this the optional keys could be declared but never emitted, and
    // the relaxed check above would never notice.
    for optional in ["parent", "sprintId", "sprintName"] {
        assert!(
            enriched.get(optional).is_some(),
            "--parent/--sprint must produce a {optional} key: {enriched}"
        );
    }
}

/// The single-issue write commands, each asserted against its declaration.
#[tokio::test]
async fn issue_write_commands_emit_exactly_the_fields_they_declare() {
    let server = MockServer::start().await;

    Mock::given(method("PUT"))
        .and(path("/rest/api/3/issue/PROJ-1"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/rest/api/3/issue/PROJ-1/comment"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "id": "10100",
            "author": { "displayName": "Alice", "accountId": "abc123" },
            "body": { "type": "doc", "version": 1, "content": [] },
            "created": "2024-01-21T09:00:00.000Z",
            "updated": "2024-01-21T09:00:00.000Z"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-1/transitions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "transitions": [{
                "id": "31", "name": "Done",
                "to": { "name": "Done", "statusCategory": { "key": "done", "name": "Done" } }
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/rest/api/3/issue/PROJ-1/transitions"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    // A numeric --sprint is resolved by ID, so no board scan is involved.
    Mock::given(method("GET"))
        .and(path("/rest/agile/1.0/sprint/5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 5, "name": "Sprint 5", "state": "active"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/rest/agile/1.0/sprint/5/issue"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    for (command, args) in [
        (
            "issues update",
            &["issues", "update", "PROJ-1", "--summary", "New", "--json"][..],
        ),
        (
            "issues comment",
            &["issues", "comment", "PROJ-1", "--body", "Hello", "--json"][..],
        ),
        (
            "issues transition",
            &["issues", "transition", "PROJ-1", "--to", "Done", "--json"][..],
        ),
        (
            "issues move",
            &["issues", "move", "PROJ-1", "--sprint", "5", "--json"][..],
        ),
    ] {
        let output = run_jira_against(&server, args);
        assert!(
            output.status.success(),
            "{command} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_json_keys_match_schema(command, &json, &[]);
    }
}

/// Issue links: listing types, creating a link, and removing one.
#[tokio::test]
async fn issue_link_commands_emit_exactly_the_fields_they_declare() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/issueLinkType"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issueLinkTypes": [{
                "id": "10000", "name": "Blocks",
                "inward": "is blocked by", "outward": "blocks"
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/rest/api/3/issueLink"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/rest/api/3/issueLink/20001"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["issues", "link-types", "--json"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("issues link-types", &json[0], &[]);

    for (command, args) in [
        (
            "issues link",
            &[
                "issues",
                "link",
                "PROJ-1",
                "--to",
                "PROJ-2",
                "--link-type",
                "Blocks",
                "--json",
            ][..],
        ),
        (
            "issues unlink",
            &["issues", "unlink", "20001", "--json"][..],
        ),
    ] {
        let output = run_jira_against(&server, args);
        assert!(
            output.status.success(),
            "{command} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_json_keys_match_schema(command, &json, &[]);
    }
}

/// `issues list-transitions` describes each transition's screen, nested
/// fields and options included; the declaration covers every level.
#[tokio::test]
async fn issues_list_transitions_emits_exactly_the_fields_it_declares() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/PROJ-1/transitions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "transitions": [{
                "id": "31", "name": "Done",
                "to": { "name": "Done", "statusCategory": { "key": "done", "name": "Done" } },
                "fields": {
                    "resolution": {
                        "name": "Resolution", "required": true, "hasDefaultValue": false,
                        "schema": { "type": "resolution" },
                        "allowedValues": [{ "id": "1", "name": "Fixed" }, { "id": "2", "name": "Duplicate" }]
                    },
                    "customfield_1": {
                        "name": "Root cause", "required": false,
                        "schema": { "type": "array", "items": "option" },
                        "allowedValues": [{ "id": "7", "value": "Config" }]
                    }
                }
            }]
        })))
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["issues", "list-transitions", "PROJ-1", "--json"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("issues list-transitions", &json[0], &[]);
    let fields = &json[0]["fields"];
    assert_eq!(fields[0]["id"], "resolution", "required fields come first");
    assert_eq!(fields[0]["allowedValues"][1]["name"], "Duplicate");
    assert_eq!(fields[1]["items"], "option");
    assert_eq!(
        fields[1]["allowedValues"][0]["name"], "Config",
        "options named by value get a name"
    );

    let output = run_jira_against(
        &server,
        &["issues", "list-transitions", "PROJ-1", "--output", "text"],
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("Resolution [resolution]: required · Fixed, Duplicate"),
        "{text}"
    );
    assert!(
        text.contains("Root cause [customfield_1]: optional · Config"),
        "{text}"
    );
}

/// The project, user, board and field listings.
#[tokio::test]
async fn read_only_listings_emit_exactly_the_fields_they_declare() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/project/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "values": [{ "id": "10000", "key": "PROJ", "name": "Project", "projectTypeKey": "software" }],
            "startAt": 0, "maxResults": 50, "total": 1, "isLast": true
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/project/PROJ"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "10000", "key": "PROJ", "name": "Project", "projectTypeKey": "software"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/project/PROJ/components"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "id": "1", "name": "api", "description": "API layer" }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/user/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "accountId": "abc123", "displayName": "Alice", "emailAddress": "alice@example.com" }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/agile/1.0/board"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "values": [{ "id": 1, "name": "Board One", "type": "scrum" }],
            "startAt": 0, "maxResults": 50, "total": 1, "isLast": true
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/field"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "id": "summary", "name": "Summary", "custom": false,
              "schema": { "type": "string" } }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accountId": "abc123",
            "displayName": "Alice",
            "emailAddress": "alice@example.com"
        })))
        .mount(&server)
        .await;

    // (command, args, the key the element list lives under, or "" for a bare object)
    for (command, args, envelope) in [
        (
            "projects list",
            &["projects", "list", "--json"][..],
            "projects",
        ),
        (
            "projects show",
            &["projects", "show", "PROJ", "--json"][..],
            "",
        ),
        (
            "projects components",
            &["projects", "components", "PROJ", "--json"][..],
            "components",
        ),
        (
            "users search",
            &["users", "search", "alice", "--json"][..],
            "users",
        ),
        ("boards list", &["boards", "list", "--json"][..], "boards"),
        ("fields list", &["fields", "list", "--json"][..], "fields"),
        ("myself", &["myself", "--json"][..], ""),
    ] {
        let output = run_jira_against(&server, args);
        assert!(
            output.status.success(),
            "{command} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let element = if envelope.is_empty() {
            &json
        } else {
            &json[envelope][0]
        };
        assert_json_keys_match_schema(command, element, &[]);
    }
}

/// Configuration and profile commands, asserted against the same contract
/// as everything else. Neither reaches the network.
#[test]
fn config_commands_emit_exactly_the_fields_they_declare() {
    let dir = TempDir::new().unwrap();
    write_config(
        dir.path(),
        "[default]\nhost = \"work.atlassian.net\"\nemail = \"me@example.com\"\ntoken = \"tok\"\n\n\
         [profiles.work]\nhost = \"work.atlassian.net\"\ntoken = \"tok2\"\n\n\
         [profiles.legacy]\nhost = \"legacy.atlassian.net\"\ntoken = \"tok3\"\n",
    )
    .unwrap();

    let output = jira_cmd(&dir).args(["config", "show"]).output().unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("config show", &json, &[]);

    let output = jira_cmd(&dir).args(["config", "path"]).output().unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("config path", &json, &[]);

    let output = jira_cmd(&dir).args(["profile", "list"]).output().unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("profile list", &json, &[]);

    let output = jira_cmd(&dir)
        .args(["profile", "use", "work"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("profile use", &json, &[]);

    let output = jira_cmd(&dir)
        .args(["profile", "remove", "work", "--yes"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("profile remove", &json, &[]);

    let output = jira_cmd(&dir)
        .args(["config", "remove", "legacy", "--yes"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("config remove", &json, &[]);
}

#[tokio::test]
async fn auth_commands_emit_their_declared_json_contracts() {
    let login_dir = TempDir::new().unwrap();
    let login = jira_cmd(&login_dir)
        .args(["auth", "login"])
        .output()
        .unwrap();
    assert!(login.status.success());
    let login_json: serde_json::Value = serde_json::from_slice(&login.stdout).unwrap();
    assert_json_keys_match_schema("auth login", &login_json, &[]);

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accountId": "user-123",
            "displayName": "Test User",
            "emailAddress": "test@example.com"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    write_config(
        dir.path(),
        &format!(
            "[default]\nhost = {:?}\nemail = \"test@example.com\"\ntoken = \"token\"\n",
            server.uri()
        ),
    )
    .unwrap();

    let status = jira_cmd(&dir).args(["auth", "status"]).output().unwrap();
    assert!(
        status.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status_json: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_json_keys_match_schema("auth status", &status_json, &[]);

    let logout = jira_cmd(&dir).args(["auth", "logout"]).output().unwrap();
    assert!(
        logout.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&logout.stderr)
    );
    let logout_json: serde_json::Value = serde_json::from_slice(&logout.stdout).unwrap();
    assert_json_keys_match_schema("auth logout", &logout_json, &[]);

    // Migration's success path necessarily writes the user's OS keychain. Keep
    // this integration suite side-effect free while still pinning the stable
    // JSON contract emitted after its transactional config/keychain update.
    let migrate_json = serde_json::json!({
        "profile": "default",
        "migrated": true,
        "credentialStore": "os-keychain"
    });
    assert_json_keys_match_schema("auth migrate", &migrate_json, &[]);
}

/// Every command whose JSON output is asserted against `jira schema` by a test
/// in this file.
///
/// This is a tripwire, not proof: it forces a decision when a command starts
/// declaring `output_fields`, because the test below fails until the command is
/// listed. Adding a name here without writing the assertion defeats it, which is
/// a deliberate act rather than the passive drift this guards against.
const COMMANDS_WITH_A_CONFORMANCE_TEST: &[&str] = &[
    "auth login",
    "auth logout",
    "auth migrate",
    "auth status",
    "boards list",
    "capabilities",
    "config init",
    "config path",
    "config remove",
    "config show",
    "doctor",
    "fields list",
    "init",
    "issues assign",
    "issues attach",
    "issues attachments",
    "issues bulk-assign",
    "issues bulk-transition",
    "issues comment",
    "issues comments",
    "issues create",
    "issues create-meta",
    "issues delete",
    "issues delete-attachment",
    "issues download-attachment",
    "issues history",
    "issues link",
    "issues link-types",
    "issues list",
    "issues list-transitions",
    "issues log-work",
    "issues mine",
    "issues move",
    "issues show",
    "issues transition",
    "issues unlink",
    "issues update",
    "myself",
    "projects components",
    "projects list",
    "projects show",
    "projects versions",
    "profile list",
    "profile remove",
    "profile use",
    "search",
    "sprints list",
    "sprints show",
    "users search",
];

#[test]
fn capabilities_json_matches_declared_output_fields() {
    let dir = TempDir::new().unwrap();
    let schema_output = jira_cmd(&dir).args(["schema"]).output().unwrap();
    let schema: serde_json::Value = serde_json::from_slice(&schema_output.stdout).unwrap();
    let fields = schema["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|command| command["name"] == "capabilities")
        .unwrap()["output_fields"]
        .as_array()
        .unwrap();
    let output = jira_cmd(&dir)
        .args(["--output", "json", "capabilities"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let actual: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_fields_match("capabilities", fields, &actual, &[]);
}

/// A command that declares `output_fields` is making a promise to an agent, and
/// an unasserted promise is how these declarations drifted from the binary in
/// the first place.
#[test]
fn every_command_declaring_output_fields_has_a_conformance_test() {
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir).args(["schema"]).output().unwrap();
    let schema: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    let declaring: std::collections::BTreeSet<&str> = schema["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["output_fields"].as_array().is_some_and(|f| !f.is_empty()))
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    let checked: std::collections::BTreeSet<&str> =
        COMMANDS_WITH_A_CONFORMANCE_TEST.iter().copied().collect();

    let unchecked: Vec<&str> = declaring.difference(&checked).copied().collect();
    assert!(
        unchecked.is_empty(),
        "these commands declare output_fields with nothing asserting the binary \
         agrees: {unchecked:?}"
    );
    let stale: Vec<&str> = checked.difference(&declaring).copied().collect();
    assert!(
        stale.is_empty(),
        "these commands are listed as checked but no longer declare output_fields: {stale:?}"
    );
}

/// Object-typed fields that deliberately declare no nested `fields`, with the
/// reason they cannot.
///
/// `assert_json_keys_match_schema` recurses only where a declaration carries
/// `fields`, so an object without them is unchecked. That is right only when the
/// keys are genuinely not fixed; everywhere else it is a gap. Pinning the list
/// means a new opaque object fails this test until someone decides which it is.
const OBJECTS_WITHOUT_A_DECLARED_SHAPE: &[(&str, &str)] = &[
    (
        "issues create.x-dry-run.fields",
        "payload keys depend on the requested and custom fields",
    ),
    (
        "issues update.x-dry-run.fields",
        "payload keys depend on the requested and custom fields",
    ),
    (
        "issues move.x-dry-run.fields",
        "common preview shape; move does not carry a fields payload",
    ),
    (
        "issues bulk-assign.x-dry-run.issues.errorDetails",
        "context keys depend on the per-issue error kind",
    ),
    (
        "issues bulk-transition.x-dry-run.issues.errorDetails",
        "context keys depend on the per-issue error kind",
    ),
    (
        "issues transition.fields",
        "field IDs depend on the workflow's transition screen",
    ),
    (
        "issues transition.x-dry-run.fields",
        "field IDs depend on the workflow's transition screen",
    ),
    (
        "issues bulk-transition.issues.fields",
        "field IDs depend on the workflow's transition screen",
    ),
    (
        "issues bulk-transition.x-dry-run.issues.fields",
        "field IDs depend on the workflow's transition screen",
    ),
    (
        "issues create-meta.fields",
        "field IDs and metadata definitions depend on the Jira create screen",
    ),
    (
        "issues bulk-assign.issues.errorDetails",
        "context keys depend on the per-issue error kind",
    ),
    (
        "issues delete.issues.errorDetails",
        "context keys depend on the per-issue error kind",
    ),
    (
        "issues delete.x-dry-run.issues.errorDetails",
        "context keys depend on the per-issue error kind",
    ),
    (
        "issues bulk-transition.issues.errorDetails",
        "context keys depend on the per-issue error kind",
    ),
    (
        "auth login.example.profiles",
        "keyed by profile name, chosen by the user",
    ),
    (
        "config init.example.profiles",
        "keyed by profile name, chosen by the user",
    ),
    (
        "init.example.profiles",
        "keyed by profile name, chosen by the user",
    ),
];

#[test]
fn every_declared_object_either_has_a_shape_or_a_stated_reason() {
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir).args(["schema"]).output().unwrap();
    let schema: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    fn collect(path: &str, fields: &[serde_json::Value], out: &mut Vec<String>) {
        for f in fields {
            let name = f["name"].as_str().unwrap();
            let child = format!("{path}.{name}");
            let is_object = f["type"] == "object";
            let nested = f["fields"]
                .as_array()
                .or_else(|| f["items"]["fields"].as_array());
            match nested {
                Some(nested) => collect(&child, nested, out),
                None if is_object => out.push(child),
                None => {}
            }
        }
    }

    let mut opaque = Vec::new();
    for command in schema["commands"].as_array().unwrap() {
        let Some(fields) = command["output_fields"].as_array() else {
            continue;
        };
        collect(command["name"].as_str().unwrap(), fields, &mut opaque);
        if let Some(preview_fields) = command["x-dry-run"]["output_fields"].as_array() {
            collect(
                &format!("{}.x-dry-run", command["name"].as_str().unwrap()),
                preview_fields,
                &mut opaque,
            );
        }
    }
    opaque.sort();

    let excused: std::collections::BTreeSet<&str> = OBJECTS_WITHOUT_A_DECLARED_SHAPE
        .iter()
        .map(|(name, _)| *name)
        .collect();
    let found: std::collections::BTreeSet<&str> = opaque.iter().map(String::as_str).collect();

    let undeclared: Vec<&str> = found.difference(&excused).copied().collect();
    assert!(
        undeclared.is_empty(),
        "these object fields declare no nested shape, so nothing checks their keys: \
         {undeclared:?} (add `fields`, or list it in OBJECTS_WITHOUT_A_DECLARED_SHAPE \
         with the reason its keys are not fixed)"
    );
    let stale: Vec<&str> = excused.difference(&found).copied().collect();
    assert!(
        stale.is_empty(),
        "these are excused from declaring a shape but no longer need to be: {stale:?}"
    );
}

// ── JIRA_READ_ONLY guard ─────────────────────────────────────────────────────

/// Every command that writes to Jira, with the shortest invocation clap accepts.
///
/// Only the required arguments are given: the guard runs before the command is
/// dispatched, so nothing here needs to be a request Jira would have honoured.
const JIRA_WRITE_INVOCATIONS: &[(&str, &[&str])] = &[
    (
        "issues create",
        &[
            "issues",
            "create",
            "--project",
            "PROJ",
            "--summary",
            "Summary",
        ],
    ),
    ("issues update", &["issues", "update", "PROJ-1"]),
    (
        "issues move",
        &["issues", "move", "PROJ-1", "--sprint", "5"],
    ),
    (
        "issues comment",
        &["issues", "comment", "PROJ-1", "--body", "text"],
    ),
    (
        "issues transition",
        &["issues", "transition", "PROJ-1", "--to", "Done"],
    ),
    (
        "issues assign",
        &["issues", "assign", "PROJ-1", "--assignee", "abc123"],
    ),
    (
        "issues link",
        &["issues", "link", "PROJ-1", "--to", "PROJ-2"],
    ),
    ("issues unlink", &["issues", "unlink", "10001"]),
    (
        "issues log-work",
        &["issues", "log-work", "PROJ-1", "--time", "1h"],
    ),
    (
        "issues attach",
        &["issues", "attach", "PROJ-1", "--file", "irrelevant.bin"],
    ),
    (
        "issues delete-attachment",
        &["issues", "delete-attachment", "10001"],
    ),
    ("issues delete", &["issues", "delete", "PROJ-1", "--yes"]),
    (
        "issues bulk-transition",
        &[
            "issues",
            "bulk-transition",
            "--jql",
            "project = PROJ",
            "--to",
            "Done",
        ],
    ),
    (
        "issues bulk-assign",
        &[
            "issues",
            "bulk-assign",
            "--jql",
            "project = PROJ",
            "--assignee",
            "abc123",
        ],
    ),
];

/// An environment variable the CLI reads is part of its interface, and one the
/// schema does not mention is one an agent has no way to find. `JIRA_DEBUG_HTTP`
/// was exactly that: documented in the README, invisible to introspection.
///
/// Scanning the source for the literals keeps the check honest. A grep of the
/// schema text would pass on a variable merely named in an error message, so the
/// assertion is that every name appears in a `"name"` or `"env"` position.
#[test]
fn every_environment_variable_the_cli_reads_is_declared_in_the_schema() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut read_by_code = std::collections::BTreeSet::new();
    let mut stack = vec![src];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            // test_support only isolates test runs from these variables.
            if path.extension().is_none_or(|e| e != "rs") || path.ends_with("test_support.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for (i, _) in text.match_indices("\"JIRA_") {
                let rest = &text[i + 1..];
                let Some(end) = rest.find('"') else { continue };
                let name = &rest[..end];
                // A whole quoted literal that is nothing but an identifier. The
                // error messages naming a variable mid-sentence are not uses.
                if name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                {
                    read_by_code.insert(name.to_string());
                }
            }
        }
    }
    assert!(
        read_by_code.contains("JIRA_HOST"),
        "the scan found no known variable, so it is broken rather than clean"
    );

    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir).args(["schema"]).output().unwrap();
    let schema: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    /// Collect every value sitting under a `name` or `env` key, at any depth.
    fn declared(value: &serde_json::Value, out: &mut std::collections::BTreeSet<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, child) in map {
                    if let (true, Some(s)) =
                        (matches!(key.as_str(), "name" | "env"), child.as_str())
                    {
                        out.insert(s.to_string());
                    }
                    declared(child, out);
                }
            }
            serde_json::Value::Array(items) => items.iter().for_each(|i| declared(i, out)),
            _ => {}
        }
    }
    let mut in_schema = std::collections::BTreeSet::new();
    declared(&schema, &mut in_schema);

    let undeclared: Vec<&String> = read_by_code.difference(&in_schema).collect();
    assert!(
        undeclared.is_empty(),
        "these environment variables change how the CLI behaves but `jira schema` \
         never names them: {undeclared:?}"
    );
}

/// The commands `jira schema` claims `JIRA_READ_ONLY` blocks.
fn schema_read_only_blocked() -> Vec<String> {
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir).args(["schema"]).output().unwrap();
    let schema: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    schema["read_only"]["blocked_commands"]
        .as_array()
        .expect("schema must declare which commands read-only mode blocks")
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect()
}

/// Commands `jira schema` marks `mutating` that `JIRA_READ_ONLY` deliberately
/// still permits, with the reason.
///
/// `mutating` is the broader claim: it says the command persists state somewhere.
/// The guard is narrower, and covers writes to Jira only, so these two sets are
/// allowed to differ. They may not differ silently, which is what the test below
/// is for.
const MUTATING_WITHOUT_WRITING_TO_JIRA: &[(&str, &str)] = &[
    ("auth login", "writes the local config file and OS keychain"),
    ("auth logout", "edits the local config file and OS keychain"),
    (
        "auth migrate",
        "moves a local credential into the OS keychain",
    ),
    ("init", "writes the local config file"),
    ("config init", "writes the local config file"),
    ("config remove", "edits the local config file"),
    ("profile use", "edits the local config file"),
    (
        "profile remove",
        "edits the local config file and OS keychain",
    ),
    (
        "issues download-attachment",
        "reads from Jira, writes the bytes to a local path",
    ),
];

/// Interactive commands that permit reads in read-only mode and guard each
/// write action inside the TUI. The TUI unit test exercises this distinction.
const MUTATING_WITH_ACTION_GUARD: &[(&str, &str)] = &[(
    "tui",
    "comment and transition keys are unavailable under a read-only profile",
)];

/// `jira schema` tells an agent which commands read-only mode blocks, so every
/// name on that list is run against a real subprocess rather than believed.
///
/// The mock server is the load-bearing assertion: a command that slipped past the
/// guard would reach it, so an empty request log is what proves nothing was
/// written.
#[tokio::test]
async fn every_command_the_schema_says_is_blocked_really_is() {
    let server = MockServer::start().await;

    let declared = schema_read_only_blocked();
    let covered: std::collections::BTreeSet<&str> = JIRA_WRITE_INVOCATIONS
        .iter()
        .map(|(name, _)| *name)
        .collect();
    let missing: Vec<&String> = declared
        .iter()
        .filter(|c| !covered.contains(c.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "the schema claims these are blocked but nothing here runs them: {missing:?}"
    );
    let unclaimed: Vec<&str> = covered
        .iter()
        .filter(|c| !declared.iter().any(|d| d == *c))
        .copied()
        .collect();
    assert!(
        unclaimed.is_empty(),
        "these are exercised here but the schema does not list them as blocked, \
         so an agent reading the contract would not know: {unclaimed:?}"
    );

    for (command, args) in JIRA_WRITE_INVOCATIONS {
        let output = run_jira_against_read_only(&server, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(exit_codes::INPUT_ERROR),
            "{command} was not refused; stderr: {stderr}"
        );
        let envelope = error_envelope(&stderr);
        assert_eq!(
            envelope["error"]["kind"], "invalid_input",
            "{command} must be refused through the standard error envelope"
        );
        let message = envelope["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("read-only"),
            "{command} failed for some other reason than the guard: {message}"
        );
    }

    let requests = server.received_requests().await.unwrap();
    let reached: Vec<String> = requests
        .iter()
        .map(|r| format!("{} {}", r.method, r.url.path()))
        .collect();
    assert!(
        reached.is_empty(),
        "read-only mode let these requests through: {reached:?}"
    );
}

/// The guard covers writes to Jira, not writes to disk, and the README says so.
/// Check the claim: a mutating command that only touches local files must still
/// run under `JIRA_READ_ONLY=1`, or an agent given read access loses the ability
/// to configure itself.
#[test]
fn config_writing_commands_still_work_in_read_only_mode() {
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir)
        .args(["--host", "example.atlassian.net", "config", "init"])
        .env("JIRA_READ_ONLY", "1")
        .env("JIRA_EMAIL", "me@example.com")
        .env("JIRA_TOKEN", "token")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "config init was refused under read-only; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = jira_cmd(&dir)
        .args(["init"])
        .env("JIRA_READ_ONLY", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "init was refused under read-only; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The guard is a hand-written `matches!` in `main.rs`, and the cost of
/// forgetting an entry is asymmetric: a command missing from it is silently
/// *permitted* to write to Jira under `JIRA_READ_ONLY=1`.
///
/// Every command the schema declares `mutating` must therefore be accounted for
/// in one of two ways: listed as blocked, or excused here with the reason it
/// writes nothing to Jira. A new mutating command fails this test until someone
/// decides which it is, and neither answer can be given by accident.
#[test]
fn every_mutating_command_is_either_guarded_or_excused() {
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir).args(["schema"]).output().unwrap();
    let schema: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    let mutating: std::collections::BTreeSet<&str> = schema["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["mutating"] == true)
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    let blocked = schema_read_only_blocked();
    let guarded: std::collections::BTreeSet<&str> = blocked.iter().map(String::as_str).collect();
    let excused: std::collections::BTreeSet<&str> = MUTATING_WITHOUT_WRITING_TO_JIRA
        .iter()
        .map(|(name, _)| *name)
        .collect();
    let action_guarded: std::collections::BTreeSet<&str> = MUTATING_WITH_ACTION_GUARD
        .iter()
        .map(|(name, _)| *name)
        .collect();

    let unaccounted: Vec<&str> = mutating
        .iter()
        .filter(|c| !guarded.contains(*c) && !excused.contains(*c) && !action_guarded.contains(*c))
        .copied()
        .collect();
    assert!(
        unaccounted.is_empty(),
        "these commands are declared mutating but nothing says whether read-only \
         mode stops them: {unaccounted:?} (add them to READ_ONLY_BLOCKED_COMMANDS \
         and the guard in main.rs, or a reason to MUTATING_WITHOUT_WRITING_TO_JIRA)"
    );

    let accounted: std::collections::BTreeSet<&str> = guarded.union(&excused).copied().collect();
    let accounted: std::collections::BTreeSet<&str> =
        accounted.union(&action_guarded).copied().collect();
    let stale: Vec<&str> = accounted
        .iter()
        .filter(|c| !mutating.contains(*c))
        .copied()
        .collect();
    assert!(
        stale.is_empty(),
        "these are listed here but the schema no longer declares them mutating: {stale:?}"
    );
}

// ── House style ───────────────────────────────────────────────────────────────

/// Em and en dashes must not appear in anything this repository publishes.
///
/// The rule is easy to state and easy to lose: dashes arrive by imitation, since
/// the surrounding prose is what gets copied. Enforcing it here means CI catches
/// a new one instead of a reader catching it after release.
///
/// The scan covers printed output and help text as well as prose, because both
/// reach a user. It skips the working notes under `.claude/`, which are local and
/// not published.
#[test]
fn no_em_or_en_dashes_in_published_files() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut scanned = 0usize;
    let mut offenders: Vec<String> = Vec::new();

    let mut stack = vec![root.join("src"), root.join("tests")];
    let mut files: Vec<std::path::PathBuf> =
        vec![root.join("README.md"), root.join("CHANGELOG.md")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }

    for path in files {
        let text = std::fs::read_to_string(&path).unwrap();
        scanned += 1;
        for (number, line) in text.lines().enumerate() {
            if line.contains('\u{2014}') || line.contains('\u{2013}') {
                let name = path.strip_prefix(root).unwrap_or(&path).display();
                offenders.push(format!("{name}:{}: {}", number + 1, line.trim()));
            }
        }
    }

    // Without this the check passes just as happily on a scan that found nothing
    // to read, which is the failure mode a clean result cannot distinguish.
    assert!(
        scanned > 5,
        "the scan read {scanned} files, so it is broken rather than clean"
    );
    assert!(
        offenders.is_empty(),
        "use a hyphen, a comma, or two sentences instead:\n{}",
        offenders.join("\n")
    );
}

// -- a downstream that stops reading (`jira ... | head`) ----------------------

/// A `/search/jql` page carrying enough issues that the rendered output cannot
/// fit in a pipe buffer, so the writer is still writing when the reader leaves.
fn oversized_search_page() -> serde_json::Value {
    let issues: Vec<serde_json::Value> = (1..=600)
        .map(|n| {
            serde_json::json!({
                "id": n.to_string(),
                "key": format!("PROJ-{n}"),
                "fields": {
                    "summary": "A summary long enough that six hundred of them add up to far more than any pipe buffer holds",
                    "status": { "name": "To Do" },
                    "issuetype": { "name": "Task" }
                }
            })
        })
        .collect();
    serde_json::json!({ "issues": issues, "isLast": true })
}

/// Rust sets `SIGPIPE` to `SIG_IGN` before `main`, which turns a closed
/// downstream into an `EPIPE` error that `println!` panics on. Piping into
/// `head` is the most ordinary thing a caller does, so it must not produce a
/// backtrace and an exit code the schema never declares.
#[tokio::test]
async fn a_downstream_that_stops_reading_does_not_panic_the_writer() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/rest/api/3/search/jql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(oversized_search_page()))
        .mount(&server)
        .await;

    let args = ["issues", "list", "--limit", "600", "--json"];

    // Control: the whole output has to outgrow any pipe buffer. Below that the
    // reader can leave without the writer ever noticing, and this test would
    // pass against a binary that panics.
    let whole = run_jira_against(&server, &args);
    assert!(
        whole.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&whole.stderr)
    );
    assert!(
        whole.stdout.len() > 128 * 1024,
        "the fixture renders {} bytes, too few to fill a pipe buffer",
        whole.stdout.len()
    );

    let dir = TempDir::new().unwrap();
    let mut child = jira_cmd(&dir)
        .args(args)
        .env("JIRA_HOST", server.uri())
        .env("JIRA_EMAIL", "test@example.com")
        .env("JIRA_TOKEN", "test-token")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    // Take one line's worth and leave, the way `head` does.
    let mut stdout = child.stdout.take().unwrap();
    let mut first = [0u8; 40];
    std::io::Read::read_exact(&mut stdout, &mut first).unwrap();
    drop(stdout);

    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("panicked"),
        "a reader that stops early must not panic the writer:\n{stderr}"
    );
    assert_ne!(
        output.status.code(),
        Some(101),
        "101 is a panic, and is not one of the declared exit codes"
    );

    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            output.status.signal(),
            Some(13),
            "the writer must die of SIGPIPE the way any other member of a pipeline does"
        );
    }
}

#[test]
fn schema_exposes_sprint_scope_epic_clearing_and_partial_success_recovery() {
    let dir = TempDir::new().unwrap();
    for (command, flag) in [
        ("issues create", "--board"),
        ("issues move", "--board"),
        ("issues update", "--clear-epic"),
    ] {
        let output = jira_cmd(&dir)
            .args(["schema", "--command", command])
            .output()
            .unwrap();
        assert!(output.status.success());
        let schema: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            schema["args"]
                .as_array()
                .unwrap()
                .iter()
                .any(|arg| arg["name"] == flag)
        );
        let partial = schema["errors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|err| err["kind"] == "partial_success")
            .unwrap();
        assert_eq!(partial["exit_code"], 8);
        assert_eq!(partial["retryable"], false);
        assert!(
            partial["description"]
                .as_str()
                .unwrap()
                .contains("recoveryCommand")
        );
    }
}

#[path = "cli/usability.rs"]
mod usability;

#[path = "cli/fields.rs"]
mod fields;

#[path = "cli/hierarchy.rs"]
mod hierarchy;

#[path = "cli/story_points.rs"]
mod story_points;

#[path = "cli/sprint_totals.rs"]
mod sprint_totals;

#[path = "cli/delete.rs"]
mod delete;

/// A 401 on a stored credential names the profile and the exact command that
/// replaces its token, because that is the one fix that works.
#[tokio::test]
async fn rejected_stored_token_names_the_profile_and_the_login_command() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/2/myself"))
        .respond_with(ResponseTemplate::new(401).set_body_string(""))
        .expect(1)
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    write_config(
        dir.path(),
        &format!(
            "[profiles.work]\nhost = \"{}\"\nauth_type = \"pat\"\napi_version = 2\ntoken = \"stale\"\ncredential_store = \"file\"\n",
            server.uri()
        ),
    )
    .unwrap();

    let output = jira_cmd(&dir)
        .args(["--profile", "work", "myself", "--output", "text"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::AUTH_ERROR));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("The token stored for profile `work` was rejected"),
        "{stderr}"
    );
    assert!(
        stderr.contains("Run `jira auth login --profile work`"),
        "{stderr}"
    );
    assert!(!stderr.contains("JIRA_TOKEN"), "{stderr}");
}

/// The Cloud API gateway refuses a scoped token that lacks a scope with a 401,
/// the same status as a revoked token. The body tells them apart, and the
/// advice follows it: a new token with more scopes, not a check for expiry.
#[tokio::test]
async fn token_missing_a_scope_is_told_which_scopes_to_add() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "code": 401,
            "message": "Unauthorized; scope does not match"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    write_config(
        dir.path(),
        &format!(
            "[profiles.work]\nhost = \"{}\"\nemail = \"me@example.com\"\ntoken = \"narrow\"\ncredential_store = \"file\"\n",
            server.uri()
        ),
    )
    .unwrap();

    let output = jira_cmd(&dir)
        .args(["--profile", "work", "myself", "--json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::AUTH_ERROR));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "auth");
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("scope does not match"), "{message}");
    assert!(
        message.contains("The token stored for profile `work` lacks a scope"),
        "{message}"
    );
    assert!(message.contains("cloudTokenScopes"), "{message}");
    assert!(
        message.contains("jira auth login --profile work"),
        "{message}"
    );
    assert!(!message.contains("expired"), "{message}");
}

#[tokio::test]
async fn environment_token_missing_a_scope_points_at_jira_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "code": 401,
            "message": "Unauthorized; scope does not match"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["myself", "--json"]);

    assert_eq!(output.status.code(), Some(exit_codes::AUTH_ERROR));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    let message = error["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("The token in JIRA_TOKEN lacks a scope"),
        "{message}"
    );
    assert!(!message.contains("auth login"), "{message}");
}

/// Board and sprint requests accept only granular Jira Software scopes, so a
/// token built from the classic list alone would fail on exactly those commands.
#[test]
fn init_json_lists_the_scopes_for_a_scoped_cloud_token() {
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir).args(["init", "--json"]).output().unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let scopes = &json["cloudTokenScopes"];

    assert_eq!(
        scopes["readOnly"],
        serde_json::json!(["read:jira-work", "read:jira-user"])
    );
    assert_eq!(
        scopes["readWrite"],
        serde_json::json!(["read:jira-work", "read:jira-user", "write:jira-work"])
    );
    let agile_read = scopes["boardsAndSprintsReadOnly"].as_array().unwrap();
    assert!(agile_read.contains(&serde_json::json!("read:sprint:jira-software")));
    assert!(agile_read.contains(&serde_json::json!("read:board-scope:jira-software")));
    assert!(
        agile_read
            .iter()
            .all(|scope| !scope.as_str().unwrap().starts_with("write:"))
    );
    assert!(
        scopes["boardsAndSprintsReadWrite"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("write:sprint:jira-software"))
    );
}

/// A token from the environment wins over any stored one, so rerunning setup
/// would not help: the advice is to replace the variable.
#[tokio::test]
async fn rejected_environment_token_points_at_jira_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(401).set_body_string(""))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["myself", "--json"]);

    assert_eq!(output.status.code(), Some(exit_codes::AUTH_ERROR));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "auth");
    let message = error["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("The token in JIRA_TOKEN was rejected"),
        "{message}"
    );
    assert!(message.contains("other than test@example.com"), "{message}");
    assert!(!message.contains("auth login"), "{message}");
}

/// `doctor` reports the same remedy in its failed authentication check.
#[tokio::test]
async fn doctor_reports_the_remedy_for_a_rejected_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(401).set_body_string(""))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["doctor", "--json"]);

    assert_eq!(output.status.code(), Some(exit_codes::AUTH_ERROR));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let detail = doctor_check(&result, "authentication")["detail"]
        .as_str()
        .unwrap();
    assert!(
        detail.contains("The token in JIRA_TOKEN was rejected"),
        "{detail}"
    );
}

/// A 403 means Jira accepted the credentials, so the error must not send the
/// user off to replace a token that works.
#[tokio::test]
async fn forbidden_request_does_not_blame_the_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
            "errorMessages": ["You do not have permission"]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["myself", "--output", "text"]);

    assert_eq!(output.status.code(), Some(exit_codes::AUTH_ERROR));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("Permission denied: You do not have permission"),
        "{stderr}"
    );
    assert!(!stderr.contains("was rejected"), "{stderr}");
    assert!(!stderr.contains("JIRA_TOKEN"), "{stderr}");
}

/// `auth status` verifies the credential against Jira, so a rejection there
/// carries the same remedy as any other command.
#[tokio::test]
async fn auth_status_reports_the_remedy_for_a_rejected_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(401).set_body_string(""))
        .expect(1)
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["auth", "status", "--output", "text"]);

    assert_eq!(output.status.code(), Some(exit_codes::AUTH_ERROR));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("The token in JIRA_TOKEN was rejected"),
        "{stderr}"
    );
}

fn init_json_for_host(host: &str) -> serde_json::Value {
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir)
        .args(["--host", host, "init", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_keys_match_schema("init", &json, &[]);
    json
}

/// `init --json --host` asks the site what it runs, so an agent gets the one
/// token page that applies instead of choosing between two.
#[tokio::test]
async fn init_json_with_host_reports_a_data_center_site_and_its_token_page() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/2/serverInfo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "baseUrl": server.uri(), "version": "10.3.25", "deploymentType": "Server"
        })))
        .mount(&server)
        .await;
    let link = format!("{}/browse/ABC-1", server.uri());

    let json = init_json_for_host(&link);

    let site = &json["site"];
    assert_eq!(site["input"], link);
    assert_eq!(site["host"], server.uri());
    assert_eq!(site["deployment"], "data_center");
    assert_eq!(site["version"], "10.3.25");
    assert_eq!(
        site["tokenUrl"],
        format!("{}/secure/ViewProfile.jspa", server.uri())
    );
    assert!(site["error"].is_null());
    // The pasted issue link is reduced to the site before building the page.
    assert_eq!(
        json["dcPatInstructions"],
        format!("{}/secure/ViewProfile.jspa", server.uri())
    );
}

/// A JIRA_HOST left in the environment is not a request to contact that site:
/// `init --json` stays offline unless `--host` is on the command line.
#[tokio::test]
async fn init_json_does_not_contact_a_host_taken_from_the_environment() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/2/serverInfo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "baseUrl": server.uri(), "version": "10.3.25", "deploymentType": "Server"
        })))
        .expect(0)
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();

    let output = jira_cmd(&dir)
        .env("JIRA_HOST", server.uri())
        .args(["init", "--json"])
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(json.get("site").is_none(), "{json}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn init_json_with_host_reports_a_cloud_site_and_the_api_token_page() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/2/serverInfo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "baseUrl": "https://acme.atlassian.net", "version": "1001.0.0-SNAPSHOT",
            "deploymentType": "Cloud"
        })))
        .mount(&server)
        .await;

    let site = init_json_for_host(&server.uri())["site"].clone();

    assert_eq!(site["deployment"], "cloud");
    assert_eq!(site["host"], "acme.atlassian.net");
    assert!(site["version"].is_null());
    assert_eq!(
        site["tokenUrl"],
        "https://id.atlassian.com/manage-profile/security/api-tokens"
    );
    assert!(site["error"].is_null());
}

/// A site that is not Jira yields no deployment and no token page, with the
/// reason, rather than a guess that it is Cloud.
#[tokio::test]
async fn init_json_with_host_reports_why_detection_failed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404).set_body_string("<html>nope</html>"))
        .mount(&server)
        .await;

    let site = init_json_for_host(&server.uri())["site"].clone();

    assert_eq!(site["host"], server.uri());
    assert!(site["deployment"].is_null());
    assert!(site["tokenUrl"].is_null());
    assert!(
        site["error"].as_str().is_some_and(|e| !e.is_empty()),
        "{site}"
    );
}

#[test]
fn init_json_with_an_unusable_host_reports_the_reason() {
    let site = init_json_for_host("not a host")["site"].clone();

    assert!(site["host"].is_null());
    assert!(site["deployment"].is_null());
    assert!(
        site["error"].as_str().is_some_and(|e| !e.is_empty()),
        "{site}"
    );
}

#[test]
fn init_json_without_host_does_not_contact_any_site() {
    let dir = TempDir::new().unwrap();
    let output = jira_cmd(&dir).args(["init", "--json"]).output().unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(json.get("site").is_none(), "{json}");
}

/// A bulk run records each item's error in its stdout summary, so a 401 there
/// carries the same remedy as a top-level failure.
#[tokio::test]
async fn bulk_item_rejected_by_401_carries_the_remedy() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/rest/api/3/search/jql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(search_page(full_issue())))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/rest/api/3/issue/PROJ-1/assignee"))
        .respond_with(ResponseTemplate::new(401).set_body_string(""))
        .mount(&server)
        .await;

    let output = run_jira_against(
        &server,
        &[
            "issues",
            "bulk-assign",
            "--jql",
            "project = PROJ",
            "--assignee",
            "abc123",
            "--yes",
            "--json",
        ],
    );

    assert!(!output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = json["issues"][0]["error"]
        .as_str()
        .unwrap_or_else(|| panic!("{json}"));
    assert!(
        error.contains("The token in JIRA_TOKEN was rejected"),
        "{error}"
    );
}

/// `doctor` checks projects after authentication; a 401 there is reported with
/// the remedy too.
#[tokio::test]
async fn doctor_project_check_rejected_by_401_carries_the_remedy() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accountId": "abc", "displayName": "Test User"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/project/search"))
        .respond_with(ResponseTemplate::new(401).set_body_string(""))
        .mount(&server)
        .await;

    let output = run_jira_against(&server, &["doctor", "--json"]);

    assert_eq!(output.status.code(), Some(exit_codes::AUTH_ERROR));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let detail = doctor_check(&result, "projects")["detail"]
        .as_str()
        .unwrap();
    assert!(
        detail.contains("The token in JIRA_TOKEN was rejected"),
        "{detail}"
    );
}

/// A profile name can hold a space, and the suggested command still has to
/// reach the shell as one `--profile` argument.
#[cfg(unix)]
#[tokio::test]
async fn suggested_login_command_quotes_a_profile_name_with_a_space() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rest/api/2/myself"))
        .respond_with(ResponseTemplate::new(401).set_body_string(""))
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    write_config(
        dir.path(),
        &format!(
            "[profiles.\"work team\"]\nhost = \"{}\"\nauth_type = \"pat\"\napi_version = 2\ntoken = \"stale\"\ncredential_store = \"file\"\n",
            server.uri()
        ),
    )
    .unwrap();

    let output = jira_cmd(&dir)
        .args(["--profile", "work team", "myself", "--output", "text"])
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let command = stderr
        .split("Run `")
        .nth(1)
        .and_then(|rest| rest.split('`').next())
        .unwrap_or_else(|| panic!("no suggested command in: {stderr}"));

    let words = std::process::Command::new("sh")
        .args(["-c", &format!("printf '%s\\n' {command}")])
        .output()
        .unwrap();
    let words = String::from_utf8(words.stdout).unwrap();
    assert_eq!(
        words.lines().collect::<Vec<_>>(),
        ["jira", "auth", "login", "--profile", "work team"],
        "{command}"
    );
}

/// The command the remedy suggests has to parse as written: `--profile` after
/// the subcommand, as well as before it.
#[test]
fn suggested_login_command_accepts_profile_after_the_subcommand() {
    let dir = TempDir::new().unwrap();
    for args in [
        &["auth", "login", "--profile", "work", "--json"][..],
        &["--profile", "work", "auth", "login", "--json"][..],
        &["init", "--host", "not a host", "--json"][..],
    ] {
        let output = jira_cmd(&dir).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// Run a command with `input` on its standard input, as a pipe delivers it.
trait OutputWithStdin {
    fn output_with_stdin(&mut self, input: &str) -> std::process::Output;
}

impl OutputWithStdin for Command {
    fn output_with_stdin(&mut self, input: &str) -> std::process::Output {
        use std::io::Write;
        let mut child = self
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

/// `auth login --with-token` declares its output under `x-with-token`, because
/// without the flag the same command prints setup instructions instead.
fn assert_login_with_token_matches_schema(actual: &serde_json::Value) {
    let schema = schema_command("auth login");
    let fields = schema["x-with-token"]["output_fields"]
        .as_array()
        .expect("auth login must declare x-with-token output_fields");
    assert_fields_match("auth login --with-token", fields, actual, &[]);
}

fn basic_auth(credentials: &str) -> String {
    use base64::Engine;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(credentials)
    )
}

fn read_config(dir: &TempDir) -> toml::Table {
    let body = std::fs::read_to_string(dir.path().join("jira").join("config.toml")).unwrap();
    toml::from_str(&body).unwrap()
}

async fn mount_one_project_v3(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/rest/api/3/project/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "values": [{ "id": "10000", "key": "PROJ", "name": "Project", "projectTypeKey": "software" }],
            "startAt": 0, "maxResults": 50, "total": 1, "isLast": true
        })))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn auth_login_with_token_saves_a_verified_cloud_profile() {
    let server = MockServer::start().await;
    mount_server_info(
        &server,
        serde_json::json!({"baseUrl": server.uri(), "deploymentType": "Cloud"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .and(header(
            "authorization",
            basic_auth("me@example.com:cloud-token").as_str(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accountId": "abc", "displayName": "Cloud User"
        })))
        .expect(1)
        .mount(&server)
        .await;
    mount_one_project_v3(&server).await;
    let dir = TempDir::new().unwrap();

    let output = jira_cmd(&dir)
        .args([
            "auth",
            "login",
            "--with-token",
            "--host",
            &server.uri(),
            "--email",
            "me@example.com",
            "--token-kind",
            "classic",
            "--credential-store",
            "file",
        ])
        .output_with_stdin("cloud-token\n");

    assert!(output.status.success(), "{output:?}");
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["profile"], "default");
    assert_eq!(result["deployment"], "cloud");
    assert_eq!(result["version"], serde_json::Value::Null);
    assert_eq!(result["user"], "Cloud User");
    assert_eq!(result["apiVersion"], 3);
    assert_eq!(result["tokenKind"], "classic");
    assert_eq!(result["projects"], "1 project accessible");
    assert_login_with_token_matches_schema(&result);

    let config = read_config(&dir);
    assert_eq!(config["active_profile"].as_str(), Some("default"));
    let profile = config["default"].as_table().unwrap();
    assert_eq!(profile["host"].as_str(), Some(server.uri().as_str()));
    assert_eq!(profile["email"].as_str(), Some("me@example.com"));
    // The newline a shell adds when echoing or reading a file is not part of the token.
    assert_eq!(profile["token"].as_str(), Some("cloud-token"));
    assert_eq!(profile["credential_store"].as_str(), Some("file"));
}

#[tokio::test]
async fn auth_login_with_token_saves_a_data_center_profile_with_its_api_version() {
    let server = MockServer::start().await;
    mount_server_info(
        &server,
        serde_json::json!({"baseUrl": server.uri(), "version": "10.3.25", "deploymentType": "DataCenter"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/2/myself"))
        .and(header("authorization", "Bearer dc-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "name": "me", "displayName": "Data Center User"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/2/project"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "id": "1", "key": "A", "name": "A" },
            { "id": "2", "key": "B", "name": "B" }
        ])))
        .expect(1)
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();

    let output = jira_cmd(&dir)
        .args([
            "--profile",
            "dc",
            "auth",
            "login",
            "--with-token",
            "--host",
            &server.uri(),
            "--read-only",
            "--credential-store",
            "file",
        ])
        .output_with_stdin("dc-token");

    assert!(output.status.success(), "{output:?}");
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["deployment"], "data_center");
    assert_eq!(result["version"], "10.3.25");
    assert_eq!(result["authType"], "pat");
    assert_eq!(result["apiVersion"], 2);
    assert_eq!(result["readOnly"], true);
    assert_eq!(result["projects"], "2 projects accessible");
    assert_login_with_token_matches_schema(&result);

    let config = read_config(&dir);
    let profile = config["profiles"]["dc"].as_table().unwrap();
    assert_eq!(profile["auth_type"].as_str(), Some("pat"));
    assert_eq!(profile["api_version"].as_integer(), Some(2));
    assert_eq!(profile["read_only"].as_bool(), Some(true));
    assert!(!profile.contains_key("email"), "{profile:?}");
}

/// Rotating a token needs only the token: the site, account and settings of
/// the profile being replaced carry over, the read-only guard included.
#[tokio::test]
async fn auth_login_with_token_rotates_the_token_of_an_existing_profile() {
    let server = MockServer::start().await;
    mount_server_info(
        &server,
        serde_json::json!({"baseUrl": server.uri(), "deploymentType": "Cloud"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .and(header(
            "authorization",
            basic_auth("me@example.com:new-token").as_str(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accountId": "abc", "displayName": "Cloud User"
        })))
        .expect(1)
        .mount(&server)
        .await;
    mount_one_project_v3(&server).await;
    let dir = TempDir::new().unwrap();
    write_config(
        dir.path(),
        &format!(
            "active_profile = \"other\"\n[profiles.other]\nhost = \"other.example.com\"\n[profiles.work]\nhost = \"{}\"\nemail = \"me@example.com\"\ntoken = \"old-token\"\ncredential_store = \"file\"\nread_only = true\n",
            server.uri()
        ),
    )
    .unwrap();

    let output = jira_cmd(&dir)
        .args(["--profile", "work", "auth", "login", "--with-token"])
        .output_with_stdin("new-token\n");

    assert!(output.status.success(), "{output:?}");
    let config = read_config(&dir);
    let profile = config["profiles"]["work"].as_table().unwrap();
    assert_eq!(profile["token"].as_str(), Some("new-token"));
    assert_eq!(profile["email"].as_str(), Some("me@example.com"));
    assert_eq!(profile["read_only"].as_bool(), Some(true));
    assert_eq!(
        config["profiles"]["other"]["host"].as_str(),
        Some("other.example.com")
    );
}

#[tokio::test]
async fn auth_login_with_a_rejected_token_saves_nothing() {
    let server = MockServer::start().await;
    mount_server_info(
        &server,
        serde_json::json!({"baseUrl": server.uri(), "deploymentType": "Cloud"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(401).set_body_string(""))
        .expect(1)
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();

    let output = jira_cmd(&dir)
        .args([
            "auth",
            "login",
            "--with-token",
            "--host",
            &server.uri(),
            "--email",
            "me@example.com",
            "--token-kind",
            "classic",
            "--credential-store",
            "file",
        ])
        .output_with_stdin("wrong-token");

    assert_eq!(output.status.code(), Some(exit_codes::AUTH_ERROR));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("A token created with scopes needs --token-kind scoped"),
        "{stderr}"
    );
    assert!(!dir.path().join("jira").join("config.toml").exists());
}

#[tokio::test]
async fn auth_login_with_token_on_cloud_requires_the_account_email() {
    let server = MockServer::start().await;
    mount_server_info(
        &server,
        serde_json::json!({"baseUrl": server.uri(), "deploymentType": "Cloud"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();

    let output = jira_cmd(&dir)
        .args(["auth", "login", "--with-token", "--host", &server.uri()])
        .output_with_stdin("token");

    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("pass --email"), "{stderr}");
}

#[test]
fn auth_login_with_token_refuses_an_empty_token() {
    let dir = TempDir::new().unwrap();

    let output = jira_cmd(&dir)
        .args([
            "auth",
            "login",
            "--with-token",
            "--host",
            "jira.example.com",
        ])
        .output_with_stdin("\n");

    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no token on standard input"), "{stderr}");
}

#[test]
fn token_login_settings_require_with_token() {
    let dir = TempDir::new().unwrap();

    let output = jira_cmd(&dir)
        .args(["auth", "login", "--token-kind", "classic"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--with-token"));
}

/// CI often keeps settings in a committed profile and injects only the secret
/// through JIRA_TOKEN. The mismatched setting is then the profile's, so the fix
/// is setup, not a variable nobody set.
#[tokio::test]
async fn doctor_blames_the_profile_when_only_the_token_comes_from_the_environment() {
    let server = MockServer::start().await;
    mount_server_info(
        &server,
        serde_json::json!({"baseUrl": server.uri(), "deploymentType": "Cloud"}),
    )
    .await;
    let dir = TempDir::new().unwrap();
    write_config(
        dir.path(),
        &format!(
            "[default]\nhost = \"{}\"\nemail = \"me@example.com\"\napi_version = 2\n",
            server.uri()
        ),
    )
    .unwrap();

    let output = jira_cmd(&dir)
        .args(["doctor", "--json"])
        .env("JIRA_TOKEN", "t")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let detail = doctor_check(&result, "deployment")["detail"]
        .as_str()
        .unwrap();
    assert!(
        detail.contains("Run `jira init --profile default`"),
        "{detail}"
    );
    assert!(!detail.contains("JIRA_API_VERSION"), "{detail}");
}

/// Pointing a profile at a different site is a new setup: the old site's
/// account is not assumed, while preferences such as read-only carry over.
#[tokio::test]
async fn auth_login_with_token_does_not_reuse_the_account_of_another_site() {
    let server = MockServer::start().await;
    mount_server_info(
        &server,
        serde_json::json!({"baseUrl": server.uri(), "deploymentType": "Cloud"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    write_config(
        dir.path(),
        "[profiles.work]\nhost = \"old.atlassian.net\"\nemail = \"old@example.com\"\ntoken = \"old\"\ncredential_store = \"file\"\nread_only = true\n",
    )
    .unwrap();

    let output = jira_cmd(&dir)
        .args([
            "--profile",
            "work",
            "auth",
            "login",
            "--with-token",
            "--host",
            &server.uri(),
        ])
        .output_with_stdin("new-token");

    assert_eq!(output.status.code(), Some(exit_codes::INPUT_ERROR));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("pass --email"), "{stderr}");
    let config = read_config(&dir);
    assert_eq!(config["profiles"]["work"]["token"].as_str(), Some("old"));
}

#[cfg(unix)]
#[path = "cli/confirm.rs"]
mod confirm;
