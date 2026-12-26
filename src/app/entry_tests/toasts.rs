//! Messages in the corner, through the whole window.
use super::*;

fn start(name: &str) -> (std::path::PathBuf, Window) {
    let root = std::env::temp_dir().join(format!("magnetite-toasts-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mut w = Window::open(&root);
    w.frame(vec![]);
    w.app.st.toasts.clear();
    (root, w)
}

#[test]
fn a_long_message_stays_inside_the_window() {
    let (root, mut w) = start("long");
    let mut area = |text: String| {
        w.app.st.toasts.clear();
        w.app.st.toast_err(text);
        for _ in 0..3 {
            w.frame(vec![]);
        }
        w.ctx.memory(|m| m.area_rect(egui::Id::new("toasts"))).unwrap()
    };
    let short = area("Saved".into());
    // A path has no spaces to break it at.
    let long = area(format!("Could not read tasks.json. The original is at /{}", "Documents/".repeat(30)));
    assert!(long.width() <= 400.0 && long.left() >= 0.0, "{long:?}");
    assert!(long.height() > short.height() * 1.5 && short.width() < 200.0, "{short:?} {long:?}");
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_undo_outlasts_plain_messages() {
    let (root, mut w) = start("undo");
    let st = &mut w.app.st;
    let inbox = st.store.inbox_id();
    let id = st.store.add_task(inbox, "Essay");
    st.delete_task_with_undo(id);
    for i in 0..6 {
        st.toast(format!("Message {i}"));
    }
    assert_eq!(st.toasts.len(), 4);
    assert_eq!(st.toasts.iter().filter(|t| t.undo_task.is_some()).count(), 1);
    assert_eq!(st.toasts.last().unwrap().text, "Message 5");
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}
