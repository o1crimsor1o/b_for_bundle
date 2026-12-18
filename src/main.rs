//! The B for Bundle desktop app (eframe/egui), for Windows and Linux.
//!
//! This file only draws: every rule about what goes into a bundle lives in [`b_for_bundle::bundle`]. The window edits one
//! [`Recipe`] (name, member folders in load order, output folder), shows the [`Plan`] for it, and runs both [`bundle::plan`] and
//! [`bundle::build`] on worker threads so large mods never freeze the window.

// Release builds on Windows start without a console window; debug builds keep it for panics and logs.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use b_for_bundle::bundle::{self, Built, Plan, Recipe};
use eframe::egui::{self, RichText};
use std::{path::PathBuf, sync::mpsc, thread};

/// The window title and the name shown in the header.
const NAME: &str = "B for Bundle";

/// How often the window wakes while a worker thread runs, to pick up its result.
const WORKER_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// One change to the member list, collected while drawing and applied afterwards so the list is not borrowed twice.
enum MemberAction {
    /// Move the member at this index one place earlier in load order.
    Up(usize),
    /// Move the member at this index one place later in load order.
    Down(usize),
    /// Take the member at this index out of the bundle.
    Remove(usize),
}

/// The app's state between frames.
struct BundleApp {
    /// The bundle being edited.
    recipe: Recipe,
    /// Where the recipe was last opened from or saved to; `None` for a new, unsaved recipe.
    recipe_path: Option<PathBuf>,
    /// Whether a build may replace archives of the same name in the output folder.
    replace: bool,
    /// The plan for the current members, or why there is none; `None` means the members changed and it is worked out again on the
    /// next frame.
    plan: Option<Result<Plan, String>>,
    /// The running plan's result channel. Dropping it abandons that plan, so one for an older member list is never shown.
    planning: Option<mpsc::Receiver<Result<Plan, String>>>,
    /// The running build's result channel; `Some` while a build runs, which also locks the controls.
    building: Option<mpsc::Receiver<Result<Built, String>>>,
    /// Whether the last finished build succeeded.
    built_ok: bool,
    /// Whether the window closes when the running build has succeeded, because the user asked to close it meanwhile.
    closing: bool,
    /// The last message for the status bar.
    notice: String,
}

impl BundleApp {
    /// Returns an app with an empty recipe.
    fn new() -> Self {
        Self { recipe: Recipe::default(), recipe_path: None, replace: false, plan: None, planning: None, building: None, built_ok: false, closing: false, notice: "Add the mod folders to bundle, in load order.".into() }
    }

    /// Forgets the plan and abandons a running one, so the next frame works it out again.
    fn refresh_plan(&mut self) {
        self.plan = None;
        self.planning = None;
    }

    /// Adds folders as members at the end of the load order and marks the plan for a refresh. Anything that is not a folder or is
    /// already listed is skipped, and the status bar says so.
    fn add_members(&mut self, folders: impl IntoIterator<Item = PathBuf>) {
        let (mut added, mut listed, mut other) = (0, 0, 0);
        for folder in folders {
            if !folder.is_dir() { other += 1; }
            else if self.recipe.members.contains(&folder) { listed += 1; }
            else { self.recipe.members.push(folder); added += 1; }
        }
        if added > 0 { self.refresh_plan(); }
        let mut notes = Vec::new();
        if added > 0 { notes.push(format!("Added {added} mod folder(s).")); }
        if listed > 0 { notes.push(format!("Skipped {listed} already in the list.")); }
        if other > 0 { notes.push(format!("Skipped {other} that are not folders; unpack a mod's archive first.")); }
        if !notes.is_empty() { self.notice = notes.join(" "); }
    }

    /// Applies one member-list change and marks the plan for a refresh. Out-of-range indexes are ignored.
    fn apply(&mut self, action: MemberAction) {
        let members = &mut self.recipe.members;
        match action {
            MemberAction::Up(index) if index > 0 && index < members.len() => members.swap(index - 1, index),
            MemberAction::Down(index) if index + 1 < members.len() => members.swap(index, index + 1),
            MemberAction::Remove(index) if index < members.len() => { members.remove(index); }
            _ => return,
        }
        self.refresh_plan();
    }

    /// Takes folders dropped onto the window as new members.
    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|input| input.raw.dropped_files.iter().map(|file| file.path().to_path_buf()).collect());
        if !dropped.is_empty() && self.building.is_none() { self.add_members(dropped); }
    }

    /// Starts a build of a copy of the recipe on a worker thread.
    fn start_build(&mut self) {
        let (sender, receiver) = mpsc::channel();
        let (recipe, replace) = (self.recipe.clone(), self.replace);
        thread::spawn(move || { let _ = sender.send(bundle::build(&recipe, replace).map_err(|error| format!("{error:#}"))); });
        self.building = Some(receiver);
        self.notice = format!("Building {}…", bundle::general_name(&self.recipe.name));
    }

    /// Starts a plan on a worker thread when there is none, or picks up a finished one. Asks for another frame while it still runs.
    fn poll_plan(&mut self, ctx: &egui::Context) {
        if self.plan.is_some() || self.recipe.members.is_empty() { return; }
        let receiver = self.planning.get_or_insert_with(|| {
            let (sender, receiver) = mpsc::channel();
            let members = self.recipe.members.clone();
            thread::spawn(move || { let _ = sender.send(bundle::plan(&members).map_err(|error| format!("{error:#}"))); });
            receiver
        });
        self.plan = match receiver.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => { ctx.request_repaint_after(WORKER_POLL); return; }
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("Reading the mod folders stopped unexpectedly.".into())),
        };
        self.planning = None;
    }

    /// Keeps the window open while a build runs, since closing it would stop the build halfway and leave its staging folder behind.
    /// The window closes by itself once the build has succeeded; after a failure it stays open to show the error.
    fn handle_close(&mut self, ctx: &egui::Context) {
        if self.building.is_some() {
            if ctx.input(|input| input.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.closing = true;
                self.notice = "Finishing the build, then closing…".into();
            }
        } else if std::mem::take(&mut self.closing) && self.built_ok {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Picks up a finished build's result, if there is one, and asks for another frame while it still runs.
    fn poll_build(&mut self, ctx: &egui::Context) {
        let Some(receiver) = &self.building else { return };
        match receiver.try_recv() {
            Ok(result) => {
                self.building = None;
                self.built_ok = result.is_ok();
                self.notice = match result { Ok(built) => built.summary(), Err(error) => format!("Could not build the bundle: {error}") };
            }
            Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(WORKER_POLL),
            Err(mpsc::TryRecvError::Disconnected) => { self.building = None; self.built_ok = false; self.notice = "The build stopped unexpectedly.".into(); }
        }
    }

    /// Opens a recipe chosen in a file dialog, replacing the current one.
    fn open_recipe(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("Bundle recipe", &["json"]).pick_file() else { return };
        match Recipe::load(&path) {
            Ok(recipe) => {
                self.recipe = recipe;
                self.refresh_plan();
                self.notice = format!("Opened {}", path.display());
                self.recipe_path = Some(path);
            }
            Err(error) => self.notice = format!("{error:#}"),
        }
    }

    /// Saves the recipe to where it came from, or asks where when it is new or `choose` is set.
    fn save_recipe(&mut self, choose: bool) {
        let path = match (&self.recipe_path, choose) {
            (Some(path), false) => path.clone(),
            _ => {
                let default = if self.recipe.name.trim().is_empty() { "bundle".to_string() } else { self.recipe.name.trim().to_string() };
                let Some(path) = rfd::FileDialog::new().add_filter("Bundle recipe", &["json"]).set_file_name(format!("{default}.json")).save_file() else { return };
                path
            }
        };
        match self.recipe.save(&path) {
            Ok(()) => { self.notice = format!("Saved {}", path.display()); self.recipe_path = Some(path); }
            Err(error) => self.notice = format!("{error:#}"),
        }
    }

    /// Draws the page: recipe controls, the member list and the plan. Kept apart from the panels so tests can draw it headless.
    fn content(&mut self, ui: &mut egui::Ui) {
        let idle = self.building.is_none();
        ui.add_enabled_ui(idle, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("New").clicked() { *self = Self::new(); }
                if ui.button("Open recipe…").clicked() { self.open_recipe(); }
                if ui.button("Save recipe").clicked() { self.save_recipe(false); }
                if ui.button("Save recipe as…").clicked() { self.save_recipe(true); }
            });
            ui.separator();
            egui::Grid::new("recipe").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label("Bundle name");
                ui.add(egui::TextEdit::singleline(&mut self.recipe.name).hint_text("e.g. Scenery").desired_width(320.0));
                ui.end_row();
                ui.label("Output folder");
                ui.horizontal(|ui| {
                    let shown = self.recipe.output_dir.as_ref().map_or("not chosen".to_string(), |path| path.display().to_string());
                    ui.label(shown);
                    if ui.button("Choose…").clicked() {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() { self.recipe.output_dir = Some(folder); }
                    }
                });
                ui.end_row();
                ui.label("Archives");
                ui.weak(match bundle::check_name(&self.recipe.name) {
                    Ok(name) => format!("{}  +  {} (when there are textures)", bundle::general_name(&name), bundle::texture_name(&name)),
                    Err(error) => error.to_string(),
                });
                ui.end_row();
            });
            ui.checkbox(&mut self.replace, "Replace archives of the same name in the output folder");
            ui.separator();
            ui.horizontal(|ui| {
                ui.heading("Mods");
                if ui.button("Add folders…").clicked() {
                    if let Some(folders) = rfd::FileDialog::new().pick_folders() { self.add_members(folders); }
                }
                if !self.recipe.members.is_empty() && ui.button("Clear").clicked() { self.recipe.members.clear(); self.refresh_plan(); }
            });
            ui.weak("Load order runs top to bottom: a later mod wins a file an earlier one also has. You can also drop folders onto the window.");
            self.member_list(ui);
        });
        ui.separator();
        self.plan_view(ui);
        ui.separator();
        ui.horizontal(|ui| {
            let ready = idle && matches!(self.plan, Some(Ok(_))) && bundle::check_name(&self.recipe.name).is_ok() && self.recipe.output_dir.is_some();
            if ui.add_enabled(ready, egui::Button::new(RichText::new("Build bundle").strong())).clicked() { self.start_build(); }
            if !idle { ui.spinner(); ui.label("Packing…"); }
        });
    }

    /// Draws the members with their load-order position and the move and remove buttons.
    fn member_list(&mut self, ui: &mut egui::Ui) {
        if self.recipe.members.is_empty() { ui.label("No mod folders yet."); return; }
        let mut action = None;
        let last = self.recipe.members.len() - 1;
        egui::ScrollArea::vertical().id_salt("members").max_height(220.0).show(ui, |ui| {
            for (index, member) in self.recipe.members.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.add_enabled(index > 0, egui::Button::new("↑").small()).on_hover_text("Load earlier").clicked() { action = Some(MemberAction::Up(index)); }
                    if ui.add_enabled(index < last, egui::Button::new("↓").small()).on_hover_text("Load later").clicked() { action = Some(MemberAction::Down(index)); }
                    if ui.small_button("Remove").clicked() { action = Some(MemberAction::Remove(index)); }
                    ui.label(format!("{}.", index + 1));
                    ui.label(member.display().to_string());
                });
            }
        });
        if let Some(action) = action { self.apply(action); }
    }

    /// Draws what a build will pack, or that the mod folders are still being read.
    fn plan_view(&mut self, ui: &mut egui::Ui) {
        if self.recipe.members.is_empty() { return; }
        self.poll_plan(&ui.ctx().clone());
        let mut refresh = false;
        ui.horizontal(|ui| {
            ui.heading("Contents");
            if ui.small_button("Check again").on_hover_text("Read the mod folders again after changing them").clicked() { refresh = true; }
        });
        match &self.plan {
            Some(Ok(plan)) => {
                ui.label(format!("{} file(s): {} general, {} texture(s). {} path(s) provided by more than one mod.", plan.files.len(), plan.general_count(), plan.texture_count(), plan.overrides.len()));
                if !plan.loose_only.is_empty() {
                    ui.colored_label(ui.visuals().warn_fg_color, format!("The game will not load {} plugin or archive file(s) from inside a bundle: {}", plan.loose_only.len(), shortened(&plan.loose_only)));
                }
                if !plan.overrides.is_empty() {
                    let member_name = |index: usize| self.recipe.members.get(index).and_then(|path| path.file_name()).map_or_else(|| "?".to_string(), |name| name.to_string_lossy().into_owned());
                    egui::CollapsingHeader::new(format!("Overridden files ({})", plan.overrides.len())).show(ui, |ui| {
                        // Only the rows in view are laid out: big mods can override tens of thousands of files. That needs rows of one
                        // height, so a long line is cut short and shown whole on hover.
                        let height = ui.text_style_height(&egui::TextStyle::Body);
                        egui::ScrollArea::vertical().id_salt("overrides").max_height(200.0).show_rows(ui, height, plan.overrides.len(), |ui, rows| {
                            for entry in &plan.overrides[rows] {
                                let losers: Vec<String> = entry.overridden.iter().map(|index| member_name(*index)).collect();
                                ui.add(egui::Label::new(format!("{}: {} wins over {}", entry.path, member_name(entry.winner), losers.join(", "))).truncate());
                            }
                        });
                    });
                }
            }
            Some(Err(error)) => { ui.colored_label(ui.visuals().warn_fg_color, error); }
            None => { ui.horizontal(|ui| { ui.spinner(); ui.label("Reading the mod folders…"); }); }
        }
        if refresh { self.refresh_plan(); }
    }
}

/// Returns the first few names joined with commas, and how many more there are.
fn shortened(names: &[String]) -> String {
    /// How many names are written out.
    const SHOWN: usize = 5;
    let mut text = names[..names.len().min(SHOWN)].join(", ");
    if names.len() > SHOWN { text.push_str(&format!(" and {} more", names.len() - SHOWN)); }
    text
}

impl eframe::App for BundleApp {
    /// Draws one frame: the header, the page and the status bar.
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_dropped_files(&ctx);
        self.poll_build(&ctx);
        self.handle_close(&ctx);
        egui::Panel::top("header").show(ui, |ui| {
            ui.add_space(4.0);
            ui.heading(RichText::new(NAME.to_uppercase()).strong());
            ui.add_space(4.0);
        });
        egui::Panel::bottom("status").show(ui, |ui| { ui.add_space(2.0); ui.label(&self.notice); ui.add_space(2.0); });
        egui::CentralPanel::default().show(ui, |ui| egui::ScrollArea::vertical().show(ui, |ui| self.content(ui)));
    }
}

/// Sets egui's fonts with its monospace font as a fallback for normal text, because only that one has the ↑ and ↓ of the move buttons.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.families.entry(egui::FontFamily::Proportional).or_default().push("Hack".into());
    ctx.set_fonts(fonts);
}

/// Returns the icon for the title bar and taskbar, or an empty one if the embedded picture cannot be decoded.
fn window_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../packaging/linux/icons/b-for-bundle-128.png")).unwrap_or_default()
}

/// Opens the window.
///
/// # Errors
/// Returns an error when no graphics context can be created.
fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([900.0, 680.0]).with_min_inner_size([640.0, 480.0]).with_drag_and_drop(true).with_app_id("b-for-bundle").with_icon(window_icon()),
        ..Default::default()
    };
    eframe::run_native(NAME, options, Box::new(|cc| { install_fonts(&cc.egui_ctx); Ok(Box::new(BundleApp::new())) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// The embedded window icon is a PNG that decodes, so the window never falls back to an empty icon.
    #[test]
    fn window_icon_decodes() {
        let icon = window_icon();
        assert_eq!((icon.width, icon.height), (128, 128));
    }

    /// Draws the page once headless and returns every text it laid out.
    fn texts(app: &mut BundleApp) -> Vec<String> {
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 900.0))), ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| { egui::CentralPanel::default().show(ui, |ui| app.content(ui)); });
        // Headless tests inspect shapes without uploading any textures.
        output.textures_delta.clear();
        output.shapes.iter().filter_map(|clipped| match &clipped.shape { egui::Shape::Text(text) => Some(text.galley.text().to_string()), _ => None }).collect()
    }

    /// Draws the page until its plan has arrived from the worker thread and returns the texts of the last frame.
    fn settled_texts(app: &mut BundleApp) -> Vec<String> {
        for _ in 0..500 {
            let shown = texts(app);
            if app.plan.is_some() { return shown; }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the plan never arrived");
    }

    /// Runs one frame of `handle_close`, with a close request from the user if `asked`, and returns the close commands it sent.
    /// egui sends commands of its own, such as the theme, which are left out.
    fn close_commands(app: &mut BundleApp, asked: bool) -> Vec<egui::ViewportCommand> {
        let ctx = egui::Context::default();
        let mut input = egui::RawInput::default();
        if asked { input.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close); }
        let mut output = ctx.run_ui(input, |ui| app.handle_close(&ui.ctx().clone()));
        output.textures_delta.clear();
        output.viewport_output.into_values().flat_map(|viewport| viewport.commands).filter(|command| matches!(command, egui::ViewportCommand::Close | egui::ViewportCommand::CancelClose)).collect()
    }

    /// Returns a fresh scratch folder for one test.
    fn scratch(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("b-for-bundle-gui-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    /// Members can be added once, reordered and removed, and every change refreshes the plan the page shows.
    #[test]
    fn the_member_list_keeps_load_order_and_the_plan_follows_it() {
        let dir = scratch("members");
        for (name, file) in [("Rocks", "Meshes/rock.nif"), ("Fixes", "Meshes/rock.nif")] {
            fs::create_dir_all(dir.join(name).join("Meshes")).unwrap();
            fs::write(dir.join(name).join(file), name).unwrap();
        }
        let mut app = BundleApp::new();
        app.add_members([dir.join("Rocks"), dir.join("Fixes"), dir.join("Rocks"), dir.join("missing")]);
        assert_eq!(app.recipe.members, [dir.join("Rocks"), dir.join("Fixes")], "duplicates and non-folders are skipped");
        assert_eq!(app.notice, "Added 2 mod folder(s). Skipped 1 already in the list. Skipped 1 that are not folders; unpack a mod's archive first.");
        let shown = settled_texts(&mut app);
        assert!(shown.iter().any(|text| text.contains("1 path(s) provided by more than one mod")), "{shown:?}");
        app.apply(MemberAction::Up(1));
        assert!(app.plan.is_none(), "reordering asks for a new plan");
        assert_eq!(app.recipe.members, [dir.join("Fixes"), dir.join("Rocks")]);
        settled_texts(&mut app);
        let Some(Ok(plan)) = &app.plan else { panic!("no plan") };
        assert_eq!(plan.overrides[0].winner, 1, "Rocks is now last, so it wins");
        app.apply(MemberAction::Down(1));
        app.apply(MemberAction::Remove(9));
        app.apply(MemberAction::Remove(0));
        assert_eq!(app.recipe.members, [dir.join("Rocks")]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A plan that is still running when the members change is abandoned, so it never shows for the new list.
    #[test]
    fn a_plan_for_an_older_member_list_is_never_shown() {
        let dir = scratch("stale-plan");
        for name in ["A", "B"] {
            fs::create_dir_all(dir.join(name)).unwrap();
            fs::write(dir.join(name).join(format!("{name}.nif")), name).unwrap();
        }
        let mut app = BundleApp::new();
        app.add_members([dir.join("A")]);
        app.poll_plan(&egui::Context::default());
        app.add_members([dir.join("B")]);
        assert!(app.planning.is_none() && app.plan.is_none());
        settled_texts(&mut app);
        assert_eq!(app.plan.as_ref().unwrap().as_ref().unwrap().files.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The page warns about plugins and archives, which the game does not load from a bundle.
    #[test]
    fn plugins_in_a_mod_show_a_warning() {
        let dir = scratch("plugin");
        fs::create_dir_all(dir.join("A")).unwrap();
        fs::write(dir.join("A/Foo.esm"), "x").unwrap();
        let mut app = BundleApp::new();
        app.add_members([dir.join("A")]);
        let shown = settled_texts(&mut app);
        assert!(shown.iter().any(|text| text.contains("will not load 1 plugin or archive file(s)") && text.contains("Foo.esm")), "{shown:?}");
        assert_eq!(shortened(&["a", "b", "c", "d", "e", "f", "g"].map(String::from)), "a, b, c, d, e and 2 more");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Closing the window waits for a running build, then goes through if it succeeded and is dropped if it failed.
    #[test]
    fn closing_waits_for_a_running_build() {
        for (succeeded, after) in [(true, vec![egui::ViewportCommand::Close]), (false, vec![])] {
            let mut app = BundleApp::new();
            assert_eq!(close_commands(&mut app, true), [], "an idle window closes as usual");
            let (_sender, receiver) = mpsc::channel();
            app.building = Some(receiver);
            assert_eq!(close_commands(&mut app, true), [egui::ViewportCommand::CancelClose]);
            assert_eq!(close_commands(&mut app, false), []);
            app.building = None;
            app.built_ok = succeeded;
            assert_eq!(close_commands(&mut app, false), after);
            assert!(!app.closing);
        }
    }

    /// Only the overridden files in view are laid out, so a long list does not slow every frame down.
    #[test]
    fn a_long_override_list_draws_only_the_rows_in_view() {
        let mut app = BundleApp::new();
        app.recipe.members = vec!["/a".into(), "/b".into()];
        let overrides = (0..5000).map(|n| bundle::Override { path: format!("meshes/{n}.nif"), winner: 1, overridden: vec![0] }).collect();
        app.plan = Some(Ok(Plan { overrides, ..Plan::default() }));
        let ctx = egui::Context::default();
        let mut rows = 0;
        // The first frames find the collapsed header and open it.
        let mut click = None;
        for time in 0..20 {
            let mut input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 900.0))), time: Some(f64::from(time)), ..Default::default() };
            if let Some(pos) = click.take() {
                input.events.push(egui::Event::PointerMoved(pos));
                for pressed in [true, false] { input.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }); }
            }
            let mut output = ctx.run_ui(input, |ui| { egui::CentralPanel::default().show(ui, |ui| app.content(ui)); });
            output.textures_delta.clear();
            let drawn: Vec<(String, egui::Pos2)> = output.shapes.iter().filter_map(|clipped| match &clipped.shape { egui::Shape::Text(text) => Some((text.galley.text().to_string(), text.pos)), _ => None }).collect();
            rows = drawn.iter().filter(|(text, _)| text.contains("wins over")).count();
            if time == 2 { click = drawn.iter().find(|(text, _)| text.starts_with("Overridden files")).map(|(_, pos)| *pos + egui::vec2(5.0, 5.0)); }
        }
        assert!((1..50).contains(&rows), "{rows} rows drawn");
    }

    /// The page explains a bad name and shows the archive names for a good one.
    #[test]
    fn the_archive_names_follow_the_typed_name() {
        let mut app = BundleApp::new();
        app.recipe.name = "a/b".into();
        assert!(texts(&mut app).iter().any(|text| text.contains("cannot contain commas")));
        app.recipe.name = "Scenery".into();
        assert!(texts(&mut app).iter().any(|text| text.starts_with("Scenery - Bundle.ba2")));
    }

    /// A build runs on the worker thread and its summary reaches the status bar.
    #[test]
    fn a_build_reports_its_result_in_the_status_bar() {
        let dir = scratch("build");
        fs::create_dir_all(dir.join("A/Meshes")).unwrap();
        fs::write(dir.join("A/Meshes/a.nif"), "a").unwrap();
        let mut app = BundleApp::new();
        app.recipe = Recipe { name: "Pack".into(), members: vec![dir.join("A")], output_dir: Some(dir.join("out")) };
        app.start_build();
        let ctx = egui::Context::default();
        for _ in 0..200 {
            app.poll_build(&ctx);
            if app.building.is_none() { break; }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(app.notice, "Built Pack - Bundle.ba2: 1 file(s) from 1 mod(s), 0 overridden");
        assert!(dir.join("out/Pack - Bundle.ba2").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    /// The arrows used on the move buttons have a glyph in the normal text font, so they do not show as boxes.
    #[test]
    fn arrow_labels_have_glyphs_in_the_normal_font() {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        // New fonts are taken up at the start of the next frame.
        let mut output = ctx.run_ui(egui::RawInput::default(), |_ui| {});
        output.textures_delta.clear();
        assert!(ctx.fonts_mut(|fonts| fonts.has_glyphs(&egui::FontId::proportional(14.0), "↑↓")), "the arrows would show as boxes");
    }
}
