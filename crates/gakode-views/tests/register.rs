use std::path::PathBuf;
use std::str::FromStr;

use gakode_contracts::ClientRequest;
use gakode_core::{InputEvent, Key};
use gakode_tui::{App, Registry, ViewSpec};

const README: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md"));

#[test]
fn register_does_not_panic_on_duplicate_bindings() {
    let mut r = Registry::new();
    gakode_views::register(&mut r);
}

fn app_with_our_bindings() -> App {
    let mut r = Registry::new();
    gakode_views::register(&mut r);
    let leader = Key::from_str("C-SPC").expect("C-SPC parses");
    App::new(r, ViewSpec::overview(), 80, 24, leader).expect("app starts")
}

fn press(app: &mut App, token: &str) {
    let key = Key::from_str(token).unwrap_or_else(|_| panic!("invalid key token: {token}"));
    app.handle_input(InputEvent::Key { key });
}

/// `Registry`'s own lookups (`matches`/`global_fn`/`create`) are `pub(crate)` to
/// `gakode_tui`, so this crate's tests have no API to list or query the real bindings
/// directly; `register_does_not_panic_on_duplicate_bindings` above already catches a
/// literal key-sequence collision via `Registry::bind`'s own panic. These two drive a real
/// `App` built from our `Registry` instead, to confirm `e S` actually dispatches
/// `project.status` and lowercase `e s` dispatches `project.shutdown`, which shows the
/// no-project notice without a project, without that introspection API.
#[test]
fn e_capital_s_dispatches_project_status() {
    let mut app = app_with_our_bindings();
    press(&mut app, "SPC");
    press(&mut app, "e");
    press(&mut app, "S");
    let outbox = app.take_outbox();
    assert!(
        outbox
            .iter()
            .any(|(_, req)| matches!(req, ClientRequest::Status)),
        "SPC e S must dispatch project.status, which requests Status"
    );
    assert!(app.has_float(), "SPC e S opens the status float");
}

#[test]
fn p_r_opens_the_directory_prompt_and_its_run_sends_project_open() {
    let mut app = app_with_our_bindings();
    press(&mut app, "SPC");
    press(&mut app, "p");
    press(&mut app, "r");
    assert!(app.has_float(), "SPC p r must open the directory prompt");
    let screen = app.screen(80, 24).join("\n");
    assert!(screen.contains("Add project directory"));
    assert!(
        screen.contains("TAB: complete"),
        "a plain Action::Prompt has no TAB hint; SPC p r must open Action::DirectoryPrompt"
    );

    for c in "/tmp/example".chars() {
        press(&mut app, &c.to_string());
    }
    press(&mut app, "RET");

    let outbox = app.take_outbox();
    assert!(
        outbox.iter().any(|(_, req)| matches!(
            req,
            ClientRequest::ProjectOpen { root, .. } if root == &PathBuf::from("/tmp/example")
        )),
        "RET in the directory prompt must queue a ProjectOpen for the typed path"
    );
}

#[test]
fn lowercase_e_s_without_a_project_shows_the_no_project_notice() {
    let mut app = app_with_our_bindings();
    press(&mut app, "SPC");
    press(&mut app, "e");
    press(&mut app, "s");
    let outbox = app.take_outbox();
    assert!(
        !outbox.iter().any(|(_, req)| matches!(
            req,
            ClientRequest::Status | ClientRequest::ProjectClose { .. }
        )),
        "lowercase e s without a project must not queue Status or ProjectClose"
    );
    assert!(
        !app.has_float(),
        "lowercase e s without a project must not open a float"
    );
    let screen = app.screen(80, 24).join("\n");
    assert!(
        screen.contains("No project selected"),
        "lowercase e s without a project must show the no-project notice"
    );
}

/// The README checks below only compare against these literal strings, not against the
/// real `Registry` (see the comment above `e_capital_s_dispatches_project_status`).
#[test]
fn readme_documents_the_shutdown_and_stop_turn_keys() {
    assert!(
        README.contains("`SPC e s`"),
        "README must document the project shutdown key"
    );
    assert!(
        README.contains("`SPC e f`, `e w`, `e r`, `e c`, `e q`"),
        "README must list e q, not e s, as the stop turn key"
    );
}

#[test]
fn readme_documents_the_global_status_keys() {
    assert!(
        README.contains("`SPC e E`, `e R`, `e S`"),
        "README must still list the e S binding"
    );
    assert!(
        README.contains("`p` filter current project"),
        "README must document the status float's p key"
    );
    assert!(
        README.contains("`i` diagnostics"),
        "README must document the status float's i key"
    );
    assert!(
        README.contains("`RET` open target in split"),
        "README must document RET opening the target in a split"
    );
}

#[test]
fn readme_documents_the_image_keys_and_limits() {
    assert!(
        README.contains("`SPC e i`, `e v`, `e x`"),
        "README must document the attach/paste/remove image bindings"
    );
    assert!(
        README.contains("RET` on image"),
        "README must document RET enlarging an inline image"
    );
    assert!(
        README.contains("5 MiB")
            && README.contains("8192 px")
            && README.contains("16,777,216 pixels"),
        "README must document the image size limits"
    );
    assert!(
        README.contains("provider requests") && README.contains("stored chat history"),
        "README must document that original images reach providers and stored history"
    );
}

#[test]
fn readme_documents_the_last_chat_sandbox_release_rule() {
    assert!(
        README.contains("Sandbox lifetime")
            && README.contains("releases that project's Bubblewrap session"),
        "README must document that deleting the last chat releases the idle sandbox"
    );
}
