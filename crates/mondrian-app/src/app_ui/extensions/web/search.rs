//! The workbench owns editing, IME and clipboard operations. The browser
//! receives a visibility mask, never a search string or a composition event.
use super::{source::Command, Localizer};
use mondrian_ui_widgets::TextInput;
use std::{cell::Cell, rc::Rc, sync::Arc};

pub(super) struct Search {
    pub field: TextInput,
    changed: Rc<Cell<bool>>,
    visible: Option<Arc<[bool]>>,
}

impl Search {
    pub fn new(l: &Localizer) -> Self {
        let changed = Rc::new(Cell::new(false));
        let dirty = changed.clone();
        let field = TextInput::new(l.text("extension-web-search")).on_change(move |_| {
            dirty.set(true);
            None
        });
        Self { field, changed, visible: None }
    }

    pub fn pending(&self) -> bool {
        self.changed.get()
    }

    pub fn includes(&self, index: usize) -> bool {
        self.visible.as_ref().is_none_or(|v| v.get(index) == Some(&true))
    }

    pub fn visibility(&mut self, commands: &[Command]) -> Option<Arc<[bool]>> {
        if self.changed.replace(false) {
            self.visible = filter(commands, self.field.text());
        }
        self.visible.clone()
    }
}

fn filter(commands: &[Command], text: &str) -> Option<Arc<[bool]>> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    // Compare a large paste against the longest candidate before allocating
    // a lowercase copy. Each source character contributes at least one byte.
    let titles: Vec<_> = commands.iter().map(|c| c.title.to_lowercase()).collect();
    let longest = titles.iter().map(String::len).max().unwrap_or_default();
    if text.chars().nth(longest).is_some() {
        return Some(vec![false; commands.len()].into());
    }
    let query = text.to_lowercase();
    let visible: Arc<[bool]> = titles.iter().map(|t| t.contains(&query)).collect();
    (!visible.iter().all(|v| *v)).then_some(visible)
}

#[test]
fn search_is_localized_and_does_not_match_an_internal_id() {
    let commands = [
        Command {
            id: "apply".into(),
            title: "导入镜头".into(),
            text: false,
            range: None,
            enabled: true,
        },
        Command {
            id: "import".into(),
            title: "Apply".into(),
            text: false,
            range: None,
            enabled: false,
        },
    ];
    assert_eq!(
        filter(&commands, "  镜头 ").as_deref(),
        Some([true, false].as_slice())
    );
    assert_eq!(
        filter(&commands, "APPLY").as_deref(),
        Some([false, true].as_slice())
    );
    assert_eq!(
        filter(&commands, &"x".repeat(10000)).as_deref(),
        Some([false, false].as_slice())
    );
    assert!(filter(&commands, "  ").is_none());
}
