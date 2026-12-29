//! An MCP (Model Context Protocol) server, so an assistant such as Claude or
//! ChatGPT can read and change tasks, notes and the calendar.
//!
//! `magnetite mcp` speaks MCP over stdio; the client starts it. [`tools`] is
//! what the assistant can do, [`server`] the protocol, and [`bridge`] makes
//! sure the window and the server never write the same data at once.
//! [`access`] is what the user lets assistants do (Settings > AI assistants).

pub mod access;
pub mod activity;
mod archive;
mod manage;
pub mod bridge;
mod draw;
mod redraw;
mod focus;
mod handover;
mod help;
mod history;
mod organize;
mod pictures;
mod planning;
mod sections;
mod server;
pub mod tools;
mod web;

use std::path::Path;

/// Serve MCP on stdin/stdout for the data folder at `root`.
pub fn run(root: &Path) -> std::io::Result<()> {
    // Off in Settings > MCP: don't connect at all. Each call checks again,
    // so turning it off later refuses calls without a restart.
    bridge::may_serve(root).map_err(std::io::Error::other)?;
    let program = handover::started();
    // A window of this very version is best served by this program, which
    // then only talks to it (see `bridge::reach`).
    let updated = || program.replaced() && !bridge::window_is_ours(root);
    let stdin = std::io::BufReader::new(std::io::stdin());
    let stdout = std::io::stdout();
    let client = std::cell::RefCell::new(String::new());
    server::serve(stdin, stdout.lock(), &|| if updated() { program.tools(root) } else { bridge::tool_list(root) }, &|name| client.replace(name.to_owned()).clear(), &|hello, msg| {
        if !updated() {
            return None;
        }
        match program.hand(root, hello, msg) {
            Ok(handed) => Some(handed),
            // Off for every version: this one says so too.
            Err(_) if bridge::may_serve(root).is_err() => None,
            // Not done here instead: the new version may have changed what is
            // allowed, or how the folder is laid out.
            Err(_) => server::not_ready(msg),
        }
    }, &mut |tool, args| {
        let answer = bridge::run_all(root, tool, args);
        bridge::note_call(root, &client.borrow(), tool, args, &answer.0);
        answer
    })
}
