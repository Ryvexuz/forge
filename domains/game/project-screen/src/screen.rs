//! The screen itself: where everything is, and what a click does.

use std::sync::Arc;

use live_link::level_document::AssetKind;
use studio_ui::controls::button::{Button, ButtonKind};
use studio_ui::controls::choice::choice;
use studio_ui::controls::drag::{self, Carried};
use studio_ui::controls::grid::Grid;
use studio_ui::controls::menu::{MenuEntry, context_menu, menu_button};
use studio_ui::controls::parts::{heading, line};
use studio_ui::controls::property::AssetDrag;
use studio_ui::controls::table::{Table, TableSource};
use studio_ui::controls::text::TextField;
use studio_ui::controls::tree::{Tree, TreeChange, TreeSource};
use studio_ui::{
    Align, CentralPanel, Context, Frame, Icon, Key, Layout, Margin, Palette, Panel, Response,
    RichText, ScrollArea, Ui, theme,
};

use crate::commands::{MORE, ON_COLLECTION, ON_FILES, ON_SEARCH};
use crate::details::{self, About, Act};
use crate::dialogs::{Naming, Question};
use crate::folders::key;
use crate::kinds::{FileKind, asset_kind, drag_kind};
use crate::librarian::{By, Listed, Order, Project, Row, Show, Task, Wanted, is_in, now};
use crate::saved::Saved;
use crate::sources::{COLUMNS, FileGrid, FileTable, by_column, check_name, counted, sorting};
use crate::{Kept, Notice, Part, Pick, ProjectScreen, folder_of, name_of};

/// Below these widths the folders and the details make room for the files.
const WITH_FOLDERS: f32 = 420.0;
const WITH_DETAILS: f32 = 640.0;
/// Points for the picture in the details.
const LARGE: f32 = 160.0;

/// The dragged files, if every one of them can go into this folder.
fn moving_into(carried: &Carried, folder: &str) -> Option<Vec<String>> {
    let assets = carried.items::<AssetDrag>()?;
    let paths: Vec<String> = assets.iter().map(|asset| asset.path.clone()).collect();
    let moves = paths.iter().any(|path| folder_of(path) != folder);
    (moves && !is_in(folder, &paths)).then_some(paths)
}

/// Folders among the files take others.
fn accept(listed: &Listed) -> impl Fn(&Carried, usize) -> bool {
    |carried, row| match &listed.rows[row] {
        Row::Folder(folder) => moving_into(carried, folder).is_some(),
        Row::File(_) => false,
    }
}

impl ProjectScreen {
    /// Show the files in all the space of `ui`. Returns what the person wants done with one.
    pub fn show(&mut self, ui: &mut Ui) -> Option<Pick> {
        let ctx = ui.ctx().clone();
        let focus = ctx.memory(|memory| memory.focused());
        if focus.is_some() && focus == self.ids[2] {
            self.part = Part::Folders;
        } else if self.has_keyboard(&ctx) {
            self.part = Part::Files;
        }
        self.say_what_is_possible();
        let mut picked = Vec::new();
        if self.has_keyboard(&ctx) && self.question.is_none() {
            picked = self.commands.take_shortcuts(&ctx);
        }

        let width = ui.available_width();
        self.places(ui, &mut picked);
        self.filters(ui);
        self.complain(ui);
        let (Some(project), Some(listed)) = (self.project.clone(), self.listed.clone()) else {
            let color = Palette::of(ui).text_weak;
            ui.label(RichText::new("Reading the project…").color(color));
            self.ask_for_list();
            return None;
        };

        let side = || Frame::new().inner_margin(Margin::symmetric(4, 0));
        let on = |id| self.commands.get(id).and_then(|command| command.checked) == Some(true);
        let (with_folders, with_details) = (on("folders"), on("details"));
        self.ids[2] = None;
        if width >= WITH_FOLDERS && with_folders {
            Panel::left("project folders")
                .frame(side())
                .default_size(170.0)
                .size_range(100.0..=width * 0.4)
                .show(ui, |ui| {
                    let height = ui.available_height();
                    Panel::bottom("project collections")
                        .frame(Frame::new())
                        .resizable(true)
                        .default_size(height * 0.35)
                        .size_range(60.0..=(height * 0.7).max(61.0))
                        .show(ui, |ui| self.collections(ui, &project, &mut picked));
                    self.folders(ui, &project, &mut picked);
                });
        }
        if width >= WITH_DETAILS && with_details {
            Panel::right("project details")
                .frame(side())
                .default_size(230.0)
                .size_range(150.0..=width * 0.5)
                .show(ui, |ui| self.details(ui, &project));
        }
        let mut opened = CentralPanel::default()
            .frame(Frame::new())
            .show(ui, |ui| self.files(ui, &project, &listed, &mut picked))
            .inner;

        for id in picked {
            let pick = self.command(id, &ctx, &listed);
            opened = opened.or(pick);
        }
        self.ask(&ctx);
        self.ask_for_list();
        opened
    }

    fn say_what_is_possible(&mut self) {
        let targets = match self.part {
            Part::Folders => (self.tree.selected().filter(|&it| it != key(""))).count(),
            Part::Files => self.selection().len(),
        };
        let project = self.project.as_ref();
        let undo = project.and_then(|project| project.undo.clone());
        let redo = project.and_then(|project| project.redo.clone());
        let from_elsewhere = project.is_some_and(|project| {
            let has = |path: &String| project.catalog.origin_of(path).is_some();
            self.targets().iter().any(has)
        });
        for (id, enabled) in [
            ("open", targets == 1),
            ("rename", targets == 1),
            ("delete", targets > 0),
            ("cut", targets > 0),
            ("copy", targets > 0),
            ("duplicate", targets > 0),
            ("paste", !self.cut.is_empty()),
            ("collect", targets > 0),
            ("save_search", self.wanted.searches()),
            ("kept_update", self.wanted.searches()),
            ("again", from_elsewhere),
            ("users", targets == 1),
            ("copy_path", targets > 0),
            ("undo", undo.is_some()),
            ("redo", redo.is_some()),
            ("back", self.at > 0),
            ("forward", self.at + 1 < self.history.len()),
            ("up", !self.wanted.folder.is_empty()),
        ] {
            if let Some(command) = self.commands.get_mut(id) {
                command.enabled = enabled;
            }
        }
        if let Some(paste) = self.commands.get_mut("paste") {
            let title = if self.copying {
                "Copy Here"
            } else {
                "Move Here"
            };
            title.clone_into(&mut paste.title);
        }
        for (id, name, step) in [("undo", "Undo", undo), ("redo", "Redo", redo)] {
            if let Some(command) = self.commands.get_mut(id) {
                command.title = step.map_or(name.to_owned(), |it| format!("{name}: {}", it.title));
            }
        }
    }

    // --- The top -----------------------------------------------------------

    /// Where the files are, and the search.
    fn places(&mut self, ui: &mut Ui, picked: &mut Vec<&'static str>) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = theme::space::XS;
            for id in ["back", "forward", "up"] {
                if let Some(command) = self.commands.get(id)
                    && let Some(icon) = command.icon
                {
                    let button = Button::icon_only(icon, &command.title);
                    let button = button.kind(ButtonKind::Flat).shortcut(command.shortcut);
                    if ui.add_enabled(command.enabled, button).clicked() {
                        picked.push(id);
                    }
                }
            }
            let search = (ui.available_width() * 0.45).clamp(90.0, 280.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                picked.extend(menu_button(
                    ui,
                    Icon::More,
                    "More for files",
                    &mut self.commands,
                    &MORE,
                ));
                let problem = self.listed.as_ref().and_then(|it| it.problem.as_deref());
                let _ = TextField::new("Find a file")
                    .hint("Find a file")
                    .icon(Icon::Search)
                    .width(search)
                    .invalid(problem)
                    .show(ui, &mut self.wanted.text);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| self.crumbs(ui));
            });
        });
    }

    /// Every folder on the way to this one, to go back to.
    fn crumbs(&mut self, ui: &mut Ui) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let folder = self.wanted.folder.clone();
        let mut way = vec![folder.as_str()];
        while let Some(&last) = way.last()
            && !last.is_empty()
        {
            way.push(folder_of(last));
        }
        way.reverse();
        // As many of the last ones as there is room for.
        let label = |path: &str| project.folders.label(key(path)).into_owned();
        let mut room = ui.available_width();
        let fits = way.iter().rev().take_while(|path| {
            let text = label(path);
            let text = ui
                .painter()
                .layout_no_wrap(text, theme::body(), Palette::of(ui).text);
            room -= text.size().x + 40.0;
            room > 0.0
        });
        let first = way.len() - fits.count().max(1);
        for path in &way[first..] {
            let name = label(path);
            let button = Button::new(&name).kind(ButtonKind::Flat);
            if ui.add(button).clicked() {
                self.go_to(path);
            }
            if *path != folder {
                let (rect, _) =
                    ui.allocate_exact_size(studio_ui::Vec2::splat(12.0), studio_ui::Sense::hover());
                Icon::ChevronRight.paint(ui.painter(), rect, Palette::of(ui).text_weak);
            }
        }
    }

    /// Which of the files show, and how.
    fn filters(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = studio_ui::vec2(theme::space::S, theme::space::XS);
            let wanted = &mut self.wanted;
            let kinds: Vec<&str> = std::iter::once("Any kind")
                .chain(FileKind::ALL.iter().map(|kind| kind.name()))
                .collect();
            let place = |kind| FileKind::ALL.iter().position(|it| *it == kind);
            let mut at = [wanted.kind.and_then(place).map_or(0, |at| at + 1)];
            let _ = choice(ui, "Kind of file", &kinds, &mut at, 100.0);
            wanted.kind = (at[0].checked_sub(1)).map(|at| FileKind::ALL[at]);

            let known = self.project.as_ref().map_or(&[][..], |it| &it.labels);
            let mut labels: Vec<&str> = vec!["Any label"];
            labels.extend(known.iter().map(|(name, _)| name.as_str()));
            // It stays even if the last file with it is gone.
            if let Some(label) = &wanted.label
                && !labels[1..].contains(&label.as_str())
            {
                labels.push(label);
            }
            let set = wanted.label.as_deref();
            let place = (1..labels.len()).find(|&at| Some(labels[at]) == set);
            let mut at = [place.unwrap_or(0)];
            let _ = choice(ui, "Label", &labels, &mut at, 100.0);
            wanted.label = (at[0] > 0).then(|| labels[at[0]].to_owned());

            let shows = Show::ALL.map(Show::name);
            let mut at = [Show::ALL
                .iter()
                .position(|it| *it == wanted.show)
                .unwrap_or(0)];
            let _ = choice(ui, "Show", &shows, &mut at, 130.0);
            wanted.show = Show::ALL[at[0]];

            let orders = By::ALL.map(By::name);
            let mut at = [By::ALL
                .iter()
                .position(|it| *it == wanted.order)
                .unwrap_or(0)];
            let _ = choice(ui, "Sort by", &orders, &mut at, 100.0);
            wanted.order = By::ALL[at[0]];
            let (icon, name) = match wanted.descending {
                false => (Icon::SortUp, "Ascending"),
                true => (Icon::SortDown, "Descending"),
            };
            if ui.add(Button::icon_only(icon, name)).clicked() {
                wanted.descending ^= true;
            }

            let grid = Button::icon_only(Icon::Grid, "Pictures").selected(!self.as_list);
            if ui.add(grid).clicked() {
                self.show_as(false);
            }
            let list = Button::icon_only(Icon::Grip, "List").selected(self.as_list);
            if ui.add(list).clicked() {
                self.show_as(true);
            }
            if !self.as_list {
                let _ = self.grid.size_slider(ui, "Picture size", 90.0);
            }
        });
    }

    /// Pictures or a list, with the same files selected.
    fn show_as(&mut self, list: bool) {
        if self.as_list == list {
            return;
        }
        let (selection, cursor) = (self.selection().clone(), self.cursor());
        self.as_list = list;
        if let Some(at) = cursor {
            self.grid.select(at);
            self.table.select(at);
        }
        self.grid.selection = selection.clone();
        self.table.selection = selection;
    }

    fn complain(&self, ui: &mut Ui) {
        let error = Palette::of(ui).error;
        let search = self.listed.as_ref().and_then(|it| it.problem.as_ref());
        for problem in search.into_iter().chain(&self.problem) {
            ui.label(RichText::new(problem).color(error));
        }
    }

    // --- The parts ---------------------------------------------------------

    fn folders(&mut self, ui: &mut Ui, project: &Project, picked: &mut Vec<&'static str>) {
        let folders = &project.folders;
        let path = |it: u64| folders.path(it).unwrap_or_default().to_owned();
        let accept = |carried: &Carried, parent: Option<u64>| {
            let folder = parent.and_then(|parent| folders.path(parent));
            folder.is_some_and(|folder| moving_into(carried, folder).is_some())
        };
        let out = Tree::new("Folders")
            .double_click_opens()
            .accept(&accept)
            .show(ui, &mut self.tree, folders);
        self.ids[2] = Some(out.response.id);
        if out.selection_changed {
            self.part = Part::Folders;
            self.about = None;
            if let Some(it) = self.tree.cursor().filter(|it| self.tree.is_selected(*it)) {
                self.go_to(&path(it));
            }
        }
        if let Some(it) = out.activated {
            self.tree.set_expanded(it, !self.tree.is_expanded(it));
        }
        if let Some(dragged) = &out.drag_started {
            let dragged: Vec<String> = dragged.iter().map(|&it| path(it)).collect();
            carry(ui, &out.response, &dragged, |_| true);
        }
        if let Some(dropped) = &out.dropped {
            let folder = path(dropped.parent.unwrap_or(key("")));
            if let Some(paths) = moving_into(&dropped.carried, &folder) {
                self.move_into(&paths, &folder);
            }
        }
        match out.change {
            Some(TreeChange::Rename { key, name }) => {
                let path = path(key);
                match check_name(project, &path, name.trim()) {
                    Ok(()) => self.rename(&path, name.trim()),
                    Err(problem) => self.notices.push(Notice::Failed(problem)),
                }
            }
            Some(TreeChange::Move { keys, parent, .. }) => {
                let paths: Vec<String> = keys.into_iter().map(&path).collect();
                self.move_into(&paths, &path(parent.unwrap_or(key(""))));
            }
            Some(TreeChange::Delete { .. }) => picked.push("delete"),
            None => {}
        }
        let menu = context_menu(&out.response, &mut self.commands, &ON_FILES);
        picked.extend(menu);
    }

    /// Labels and saved searches, to get to their files with a click.
    fn collections(&mut self, ui: &mut Ui, project: &Project, picked: &mut Vec<&'static str>) {
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let add = "New Collection from the Selected Files";
            let (open, new) = heading(ui, "Collections", add);
            if new.clicked() {
                match self.targets() {
                    none if none.is_empty() => {
                        let text = "Select the files for the new collection first";
                        self.notices.push(Notice::Failed(text.to_owned()));
                    }
                    _ => picked.push("collect"),
                }
            }
            for (label, files) in project.labels.iter().filter(|_| open) {
                let kept = Kept::Collection(label.clone());
                let mut wanted = Wanted {
                    label: Some(label.clone()),
                    ..Wanted::default()
                };
                (wanted.order, wanted.descending) = (self.wanted.order, self.wanted.descending);
                let on = self.wanted == wanted;
                let count = files.to_string();
                let row = line(ui, Icon::Folder, "Collection", label, &count, on);
                let into = |carried: &Carried| carried.items::<AssetDrag>().is_some();
                if let Some(over) = drag::over(ui, &row, into).filter(|over| over.dropped)
                    && let Some(assets) = over.carried.items::<AssetDrag>()
                {
                    let paths = assets.iter().map(|asset| asset.path.clone()).collect();
                    self.label(paths, label, true);
                }
                self.keep(&row, kept, &wanted, picked);
            }
            ui.add_space(theme::space::S);
            let (open, new) = heading(ui, "Saved Searches", "Save This Search");
            if new.clicked() {
                match self.wanted.searches() {
                    true => picked.push("save_search"),
                    false => {
                        let text = "Search for something first, or set a filter";
                        self.notices.push(Notice::Failed(text.to_owned()));
                    }
                }
            }
            for Saved { name, wanted } in project.searches.iter().filter(|_| open) {
                let on = self.wanted == *wanted;
                let row = line(ui, Icon::Search, "Search", name, "", on);
                self.keep(&row, Kept::Search(name.clone()), wanted, picked);
            }
        });
    }

    /// What a click on a collection or a search does.
    fn keep(
        &mut self,
        row: &Response,
        kept: Kept,
        wanted: &Wanted,
        picked: &mut Vec<&'static str>,
    ) {
        if row.clicked() {
            self.go_to(&wanted.folder);
            self.wanted = wanted.clone();
            self.part = Part::Files;
        }
        if row.secondary_clicked() || row.has_focus() {
            self.kept.clone_from(&kept);
            if row.has_focus() && row.ctx.input(|input| input.key_pressed(Key::Delete)) {
                picked.push("kept_delete");
            }
        }
        if self.kept == kept {
            let entries: &[MenuEntry] = match kept {
                Kept::Search(_) => &ON_SEARCH,
                _ => &ON_COLLECTION,
            };
            picked.extend(context_menu(row, &mut self.commands, entries));
        }
    }

    fn change_kept(&mut self, id: &str) {
        let Some(project) = self.project.clone().filter(|_| !self.busy) else {
            return;
        };
        let mut list = project.searches.clone();
        match (id, self.kept.clone()) {
            ("kept_delete", Kept::Collection(label)) => {
                let entries = project.catalog.entries().iter();
                let has = |path: &str| project.catalog.labels_of(path).any(|it| it == label);
                let files = entries.filter(|entry| has(&entry.path));
                let paths = files.map(|entry| entry.path.clone()).collect();
                self.label(paths, &label, false);
            }
            ("kept_delete", Kept::Search(name)) => {
                list.retain(|it| it.name != name);
                self.busy = true;
                let said = format!("Deleted the search {name}");
                self.order(Order::Go(Task::Save(list, said), None));
            }
            ("kept_update", Kept::Search(name)) => {
                for saved in &mut list {
                    if saved.name == name {
                        saved.wanted = self.wanted.clone();
                    }
                }
                self.busy = true;
                let said = format!("Changed the search {name}");
                self.order(Order::Go(Task::Save(list, said), None));
            }
            ("kept_rename", Kept::Search(name)) => {
                self.question = Some(Question::Name {
                    what: Naming::Again(name.clone()),
                    text: name,
                });
            }
            _ => {}
        }
    }

    fn label(&mut self, paths: Vec<String>, label: &str, on: bool) {
        if !self.busy {
            self.busy = true;
            let label = label.to_owned();
            self.order(Order::Go(Task::Label { paths, label, on }, None));
        }
    }

    fn details(&mut self, ui: &mut Ui, project: &Project) {
        if self.about.is_none() {
            // The folder that was gone to is no selection of files, but it has facts, too.
            self.about = Some(About::new(project, self.targets()));
        }
        let Some(about) = &self.about else {
            return;
        };
        let pixels = LARGE * ui.pixels_per_point();
        let picture = (about.entry.as_ref().zip(self.previews.as_ref()))
            .map(|(entry, previews)| previews.picture(&project.catalog, entry, pixels));
        let act = {
            let label = &mut self.new_label;
            details::show(ui, project, about, picture, label, &self.wrong, now())
        };
        match act {
            None => {}
            Some(Act::Go(path)) => self.reveal(&path),
            Some(Act::Find(show)) => {
                self.go_to("");
                self.stop_searching();
                self.wanted.show = show;
            }
            Some(Act::Users(path)) => self.find_users(&path),
            Some(Act::Repair(missing, found)) => self.plan(Task::Repair(missing, found)),
            Some(Act::Again(paths)) => self.plan(Task::Again(paths)),
            Some(Act::Label(label, on)) => {
                let paths = about.files.clone();
                self.label(paths, &label, on);
            }
        }
    }

    fn find_users(&mut self, path: &str) {
        self.go_to("");
        self.stop_searching();
        self.wanted.text = format!("uses:\"{path}\"");
    }

    fn files(
        &mut self,
        ui: &mut Ui,
        project: &Arc<Project>,
        listed: &Arc<Listed>,
        picked: &mut Vec<&'static str>,
    ) -> Option<Pick> {
        let height = (ui.available_height() - theme::size::CONTROL).max(theme::size::CONTROL);
        let empty = match () {
            () if listed.wanted.searches() => "No file fits",
            () if listed.wanted.folder.is_empty() && self.scanning() => "Looking for files…",
            () => "This folder is empty",
        };
        let opened = if self.as_list {
            self.list(ui, project, listed, (height, empty), picked)
        } else {
            self.pictures(ui, project, listed, (height, empty), picked)
        };

        let folders = listed
            .rows
            .iter()
            .take_while(|row| matches!(row, Row::Folder(_)));
        let folders = folders.count();
        let mut parts = Vec::new();
        if folders > 0 {
            parts.push(counted(folders, "folder", "folders"));
        }
        parts.push(counted(listed.rows.len() - folders, "file", "files"));
        match self.selection().len() {
            0 => {}
            1 => {
                let one = self.selection().iter().next();
                let one = one.and_then(|at| listed.rows.get(at));
                parts.push(one.map_or(String::new(), |row| row.path().to_owned()));
            }
            many => parts.push(counted(many, "selected", "selected")),
        }
        let color = Palette::of(ui).text_weak;
        let label = RichText::new(parts.join("   ·   ")).color(color);
        let inside = Frame::new().inner_margin(Margin::symmetric(theme::space::S as i8, 0));
        inside.show(ui, |ui| {
            ui.add(studio_ui::egui::Label::new(label).truncate())
        });
        self.open_row(listed, opened?)
    }

    fn pictures(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        listed: &Listed,
        (height, empty): (f32, &str),
        picked: &mut Vec<&'static str>,
    ) -> Option<usize> {
        let wrong = self.wrong.clone();
        let source = FileGrid {
            listed,
            project,
            previews: self.previews.as_ref(),
            pixels: self.grid.size * ui.pixels_per_point(),
            wrong: &wrong,
        };
        if let Some(path) = &self.rename_next
            && self.show_next.is_empty()
            && let Some(at) = listed.place(path)
        {
            self.grid.rename(&source, at);
            self.rename_next = None;
        }
        let accept = accept(listed);
        let out = Grid::new("Project files")
            .height(height)
            .empty_text(empty)
            .drag_items()
            .accept(&accept)
            .show(ui, &mut self.grid, &source);
        self.ids[0] = Some(out.response.id);
        self.ids[1] = None;
        self.after(&out.response, out.selection_changed, picked);
        if let Some(rows) = out.drag_started {
            carry_rows(ui, &out.response, listed, &rows);
        }
        self.drop_on(listed, out.dropped);
        self.take_drop(ui, &out.response);
        if let Some((item, name)) = out.renamed {
            self.rename(listed.rows[item].path(), &name);
        }
        // What shows, then a page in both directions.
        let page = out.visible.len().max(1);
        let after = out.visible.end..(out.visible.end + page).min(listed.rows.len());
        let before = out.visible.start.saturating_sub(page)..out.visible.start;
        let rows = out.visible.clone().chain(after).chain(before);
        self.want_pictures(ui, project, listed, rows);
        out.activated
    }

    fn list(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        listed: &Listed,
        (height, empty): (f32, &str),
        picked: &mut Vec<&'static str>,
    ) -> Option<usize> {
        let now = now();
        let wrong = self.wrong.clone();
        let source = FileTable {
            listed,
            project,
            now,
            wrong: &wrong,
        };
        if let Some(path) = &self.rename_next
            && self.show_next.is_empty()
            && let Some(at) = listed.place(path)
        {
            self.table.edit(&source, at, 0);
            self.rename_next = None;
        }
        let shown = sorting(listed.wanted.order, listed.wanted.descending);
        self.table.sort = shown;
        let accept = accept(listed);
        let out = Table::new("Project files", &COLUMNS)
            .height(height)
            .empty_text(empty)
            .editable()
            .drag_rows()
            .accept(&accept)
            .show(ui, &mut self.table, &source);
        self.ids[0] = None;
        self.ids[1] = Some(out.response.id);
        // A click on a header asks for another order.
        if self.table.sort != shown {
            self.wanted.order = self.table.sort.map_or(By::Best, |it| by_column(it.column));
            self.wanted.descending = self.table.sort.is_some_and(|it| it.descending);
            self.table.sort = shown;
        }
        self.after(&out.response, out.selection_changed, picked);
        if let Some(rows) = out.drag_started {
            carry_rows(ui, &out.response, listed, &rows);
        }
        self.drop_on(listed, out.dropped);
        self.take_drop(ui, &out.response);
        if let Some(change) = out.change.filter(|change| change.column == 0) {
            let row = &listed.rows[change.row];
            let name = change.text.trim();
            if name != row.name() && source.check(change.row, 0, name).is_ok() {
                self.rename(row.path(), name);
            }
        }
        self.want_pictures(ui, project, listed, std::iter::empty());
        out.activated
    }

    fn drop_on(&mut self, listed: &Listed, dropped: Option<(Carried, usize)>) {
        if let Some((carried, row)) = dropped {
            let folder = listed.rows[row].path();
            if let Some(paths) = moving_into(&carried, folder) {
                self.move_into(&paths, folder);
            }
        }
    }

    /// Files from a file manager go into the folder that shows.
    fn take_drop(&mut self, ui: &Ui, response: &Response) {
        if let Some(files) = drag::files_over(ui, response, |_| true)
            && !files.dropped.is_empty()
        {
            self.bring_in(files.dropped);
        }
    }

    /// The same for both ways to show files.
    fn after(
        &mut self,
        response: &Response,
        selection_changed: bool,
        picked: &mut Vec<&'static str>,
    ) {
        if selection_changed {
            self.about = None;
            self.part = Part::Files;
        }
        picked.extend(context_menu(response, &mut self.commands, &ON_FILES));
    }

    fn want_pictures(
        &mut self,
        ui: &Ui,
        project: &Project,
        listed: &Listed,
        rows: impl Iterator<Item = usize>,
    ) {
        let Some(previews) = &mut self.previews else {
            return;
        };
        let scale = ui.pixels_per_point();
        let small = self.grid.size * scale;
        let rows = rows.filter_map(|row| match listed.rows.get(row) {
            Some(Row::File(entry)) => Some((&**entry, small)),
            _ => None,
        });
        let large = self.about.as_ref().and_then(|about| about.entry.as_deref());
        let large = large.map(|entry| (entry, LARGE * scale));
        previews.want(&project.catalog, large.into_iter().chain(rows));
    }

    // --- Commands ----------------------------------------------------------

    fn open_row(&mut self, listed: &Listed, row: usize) -> Option<Pick> {
        let path = match listed.rows.get(row)? {
            Row::Folder(folder) => {
                self.go_to(folder);
                return None;
            }
            Row::File(entry) => entry.path.clone(),
        };
        match (FileKind::of(&path), asset_kind(&path)) {
            (FileKind::Level, _) => Some(Pick::Level(path)),
            (FileKind::Texts, _) => Some(Pick::Edit(path)),
            (
                _,
                Some(
                    AssetKind::Animation
                    | AssetKind::SoundBank
                    | AssetKind::Effect
                    | AssetKind::Decal
                    | AssetKind::Material
                    | AssetKind::Mind
                    | AssetKind::Screen
                    | AssetKind::Script
                    | AssetKind::Sequence,
                ),
            ) => Some(Pick::Edit(path)),
            (_, Some(_)) => Some(Pick::Place(path)),
            _ => {
                let text = format!("Nothing in Studio opens {}", name_of(&path));
                self.notices.push(Notice::Failed(text));
                None
            }
        }
    }

    fn command(&mut self, id: &'static str, ctx: &Context, listed: &Listed) -> Option<Pick> {
        let targets = self.targets();
        match id {
            "open" => match self.part {
                Part::Files => {
                    let row = self.selection().iter().next()?;
                    return self.open_row(listed, row);
                }
                Part::Folders => {
                    if let Some(folder) = targets.first() {
                        self.tree.set_expanded(key(folder), true);
                    }
                }
            },
            "rename" => self.start_rename(listed),
            "delete" if !targets.is_empty() => self.plan(Task::Delete(targets)),
            "new_folder" => self.new_folder(),
            "cut" | "copy" => {
                self.cut = targets;
                self.copying = id == "copy";
            }
            "paste" if self.copying => {
                // They stay, for the next folder.
                let folder = self.wanted.folder.clone();
                self.copy_into(self.cut.clone(), &folder);
            }
            "duplicate" => {
                // Beside the first one, which is where all of them are, except for a search.
                let folder = targets
                    .first()
                    .map_or("", |path| folder_of(path))
                    .to_owned();
                self.copy_into(targets, &folder);
            }
            "bring_in" => return Some(Pick::BringIn),
            "collect" if !targets.is_empty() => {
                self.question = Some(Question::Name {
                    what: Naming::Collection(targets),
                    text: String::new(),
                });
            }
            "save_search" => {
                self.question = Some(Question::Name {
                    what: Naming::Search,
                    text: self.wanted.text.trim().to_owned(),
                });
            }
            "kept_rename" | "kept_update" | "kept_delete" => self.change_kept(id),
            "paste" => {
                let folder = self.wanted.folder.clone();
                let paths = std::mem::take(&mut self.cut);
                match is_in(&folder, &paths) {
                    true => {
                        let text = "A folder cannot be moved into itself".to_owned();
                        self.notices.push(Notice::Failed(text));
                    }
                    false => self.move_into(&paths, &folder),
                }
            }
            "again" => self.plan(Task::Again(targets)),
            "users" => {
                if let Some(path) = targets.first() {
                    self.find_users(path);
                }
            }
            "copy_path" => ctx.copy_text(targets.join("\n")),
            "undo" => self.undo(),
            "redo" => self.redo(),
            "back" => self.step_back(-1),
            "forward" => self.step_back(1),
            "up" => {
                let below = self.wanted.folder.clone();
                self.go_to(folder_of(&below));
                self.show_next = vec![below];
            }
            "deleted" => self.question = Some(Question::Deleted),
            "look" => {
                let root = self.root.clone();
                self.rescan(ctx, &root);
            }
            "folders" | "details" => {
                if let Some(command) = self.commands.get_mut(id) {
                    command.checked = command.checked.map(|on| !on);
                }
            }
            _ => {}
        }
        None
    }

    fn start_rename(&mut self, listed: &Listed) {
        let Some(project) = self.project.clone() else {
            return;
        };
        if self.part == Part::Folders {
            if let Some(it) = self.tree.cursor().filter(|it| *it != key("")) {
                self.tree.rename(&project.folders, it);
            }
            return;
        }
        let Some(row) = self.selection().iter().next() else {
            return;
        };
        if self.as_list {
            let wrong = self.wrong.clone();
            let source = FileTable {
                listed,
                project: &project,
                now: 0,
                wrong: &wrong,
            };
            self.table.edit(&source, row, 0);
        } else {
            let wrong = self.wrong.clone();
            let source = FileGrid {
                listed,
                project: &project,
                previews: None,
                pixels: 0.0,
                wrong: &wrong,
            };
            self.grid.rename(&source, row);
        }
    }
}

/// Take files along, for folders, slots and the 3D view.
fn carry(ui: &Ui, from: &Response, paths: &[String], folder: impl Fn(&str) -> bool) {
    let assets: Vec<AssetDrag> = (paths.iter())
        .map(|path| AssetDrag {
            kind: if folder(path) {
                "folder"
            } else {
                drag_kind(path)
            }
            .to_owned(),
            path: path.clone(),
        })
        .collect();
    let icon = match assets.as_slice() {
        [one] if one.kind == "folder" => Icon::Folder,
        [one] => FileKind::of(&one.path).icon(),
        _ => Icon::File,
    };
    drag::carry(ui, from, assets, crate::sources::named(paths), Some(icon));
}

fn carry_rows(ui: &Ui, from: &Response, listed: &Listed, rows: &[usize]) {
    let rows = rows.iter().filter_map(|&row| listed.rows.get(row));
    let folders: Vec<&str> = (rows.clone())
        .filter_map(|row| match row {
            Row::Folder(path) => Some(path.as_str()),
            Row::File(_) => None,
        })
        .collect();
    let paths: Vec<String> = rows.map(|row| row.path().to_owned()).collect();
    carry(ui, from, &paths, |path| folders.contains(&path));
}
