use editor_core::{Selection, SelectionSet};
use gpui::{Context, Window};

use crate::{
    ArtStorm, Buffer,
    editor::{EditorLayout, Viewport},
    fold::Folds,
};

pub(crate) type PaneId = u64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SplitDirection {
    Right,
    Down,
}

#[derive(Clone)]
pub(crate) struct TabView {
    pub buffer: u64,
    pub viewport: Viewport,
    pub folds: Folds,
}

pub(crate) struct Pane {
    pub id: PaneId,
    pub tabs: Vec<TabView>,
    pub selected: Option<u64>,
    pub layout: Option<EditorLayout>,
    pub open_generation: u64,
}

impl Pane {
    pub fn new(id: PaneId) -> Self {
        Self {
            id,
            tabs: Vec::new(),
            selected: None,
            layout: None,
            open_generation: 0,
        }
    }

    pub fn selected_view(&self) -> Option<&TabView> {
        let id = self.selected?;
        self.tabs.iter().find(|view| view.buffer == id)
    }

    pub fn selected_view_mut(&mut self) -> Option<&mut TabView> {
        let id = self.selected?;
        self.tabs.iter_mut().find(|view| view.buffer == id)
    }

    pub fn remove(&mut self, id: u64) {
        if let Some(index) = self.tabs.iter().position(|view| view.buffer == id) {
            self.tabs.remove(index);
            if self.selected == Some(id) {
                self.selected = self
                    .tabs
                    .get(index)
                    .or_else(|| self.tabs.last())
                    .map(|view| view.buffer);
                self.layout = None;
            }
        }
    }
}

impl Buffer {
    pub fn selections_in(&self, pane: PaneId) -> &SelectionSet {
        let document = &self.file.document;
        if self.selection_pane == pane {
            document.selections()
        } else {
            document
                .secondary_selections()
                .expect("shared buffer has two selection sets")
        }
    }

    pub fn select_in(&mut self, pane: PaneId, selection: Selection) {
        if self.selection_pane == pane {
            self.file.document.select(selection);
        } else {
            self.file
                .document
                .set_secondary_selections(Some(SelectionSet::single(selection)));
        }
    }

    pub fn activate_in(&mut self, pane: PaneId) {
        if self.selection_pane != pane {
            self.file.document.swap_selections();
            self.selection_pane = pane;
        }
    }

    pub fn keep_selection(&mut self, pane: PaneId) {
        self.activate_in(pane);
        self.file.document.set_secondary_selections(None);
    }
}

impl ArtStorm {
    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.id == id)
    }

    pub fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|pane| pane.id == id)
    }

    pub fn active_pane(&self) -> &Pane {
        self.pane(self.active_pane).expect("active pane is open")
    }

    pub fn active_pane_mut(&mut self) -> &mut Pane {
        self.pane_mut(self.active_pane)
            .expect("active pane is open")
    }

    pub fn buffer(&self, id: u64) -> Option<&Buffer> {
        self.buffers.iter().find(|buffer| buffer.id == id)
    }

    pub fn buffer_mut(&mut self, id: u64) -> Option<&mut Buffer> {
        self.buffers.iter_mut().find(|buffer| buffer.id == id)
    }

    pub fn split(&mut self, direction: SplitDirection, window: &Window, cx: &mut Context<Self>) {
        self.split_direction = direction;
        if self.panes.len() == 1 {
            self.finish_input_composition(window, cx);
            let view = self.active_pane().selected_view().cloned();
            self.next_pane_id += 1;
            let mut pane = Pane::new(self.next_pane_id);
            if let Some(view) = view {
                let document = &mut self.tab_mut().unwrap().file.document;
                document.set_secondary_selections(Some(document.selections().clone()));
                pane.selected = Some(view.buffer);
                pane.tabs.push(view);
            }
            let id = pane.id;
            self.panes.push(pane);
            self.focus_pane(id, window, cx);
        }
        cx.notify();
    }

    pub fn merge_panes(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.panes.len() < 2 {
            return;
        }
        self.release_input(window, cx);
        let keep = self.active_pane;
        let removed = self.panes.remove(usize::from(self.panes[0].id == keep));
        for view in removed.tabs {
            let id = view.buffer;
            let pane = self.active_pane_mut();
            if pane.tabs.iter().any(|tab| tab.buffer == id) {
                self.buffer_mut(id).unwrap().keep_selection(keep);
            } else {
                pane.tabs.push(view);
                self.buffer_mut(id).unwrap().selection_pane = keep;
            }
        }
        let pane = self.active_pane_mut();
        if pane.selected.is_none() {
            pane.selected = removed.selected;
        }
        self.sync_editor_context(window, cx);
    }

    pub fn next_pane(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Some(pane) = self.panes.iter().find(|pane| pane.id != self.active_pane) {
            self.focus_pane(pane.id, window, cx);
        }
    }

    pub fn focus_pane(&mut self, pane: PaneId, window: &Window, cx: &mut Context<Self>) {
        if self.active_pane != pane && self.pane(pane).is_some() {
            self.release_input(window, cx);
            self.active_pane = pane;
            self.sync_editor_context(window, cx);
        }
    }

    pub fn select_tab(&mut self, pane: PaneId, id: u64, window: &Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.pane_mut(pane) {
            editor.open_generation += 1;
            self.release_input(window, cx);
            self.active_pane = pane;
            self.active_pane_mut().selected = Some(id);
            self.sync_editor_context(window, cx);
        }
    }

    pub fn show_tab(&mut self, pane: PaneId, id: u64, window: &Window, cx: &mut Context<Self>) {
        if pane == self.active_pane {
            self.release_input(window, cx);
        } else if self.active_pane().selected == Some(id) {
            self.finish_input_composition(window, cx);
        }
        let editor = self.pane_mut(pane).expect("file targets an open pane");
        if !editor.tabs.iter().any(|view| view.buffer == id) {
            editor.tabs.push(TabView {
                buffer: id,
                viewport: Viewport::revealing(),
                folds: Folds::default(),
            });
            let buffer = self.buffer_mut(id).unwrap();
            if buffer.selection_pane != pane {
                let document = &mut buffer.file.document;
                document.set_secondary_selections(Some(document.selections().clone()));
            }
        }
        self.pane_mut(pane).unwrap().selected = Some(id);
        if pane == self.active_pane {
            self.sync_editor_context(window, cx);
        } else {
            cx.notify();
        }
    }

    pub fn release_input(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.dismiss_context_menu(cx);
        self.finish_input_composition(window, cx);
        self.picker = None;
        if let Some(panel) = &mut self.git {
            panel.focus = None;
        }
        if let Some(find) = &mut self.find {
            find.focused = None;
        }
        self.dragging = false;
    }

    pub fn sync_editor_context(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.suggestions = None;
        let pane = self.active_pane;
        if let Some(buffer) = self.tab_mut() {
            buffer.activate_in(pane);
            self.refresh_find(window, cx);
        } else {
            self.find = None;
        }
        cx.notify();
    }
}
