//! The basic controls, driven only through input events.

use studio_ui::accesskit::{Action, ActionData, Role, Toggled};
use studio_ui::controls::board::Board;
use studio_ui::controls::button::{Button, checkbox};
use studio_ui::controls::choice::choice;
use studio_ui::controls::color::{ColorSpec, color_field, from_hex, to_hex};
use studio_ui::controls::dialog::{Answer, Dialog};
use studio_ui::controls::menu::{Menu, MenuEntry, context_menu, menu_bar};
use studio_ui::controls::number::{NumberField, NumberSpec};
use studio_ui::controls::palette::CommandPalette;
use studio_ui::controls::progress::progress;
use studio_ui::controls::property::{AssetDrag, AssetSpec, PropertyGrid};
use studio_ui::controls::slider::slider;
use studio_ui::controls::text::TextField;
use studio_ui::controls::toast::{ToastKind, Toasts};
use studio_ui::controls::toolbar::{ToolbarItem, toolbar};
use studio_ui::egui::Event;
use studio_ui::harness::Harness;
use studio_ui::input::window_events;
use studio_ui::{
    Command, CommandSet, Edit, Icon, Key, Modifiers, Palette, Pos2, Rect, Shortcut, Step, Theme,
    UndoRecorder, pos2, vec2,
};
use window_input::events::EventKind;

/// A value with its undo steps, the way an application would hold it.
struct Edited<T> {
    value: T,
    recorder: UndoRecorder<T>,
    steps: Vec<Step<T>>,
    began: usize,
    live: usize,
    cancelled: usize,
}

impl<T: Clone + PartialEq> Edited<T> {
    fn new(value: T) -> Self {
        Self {
            value,
            recorder: UndoRecorder::default(),
            steps: Vec::new(),
            began: 0,
            live: 0,
            cancelled: 0,
        }
    }

    fn edit(&mut self, control: impl FnOnce(&mut T) -> Edit) {
        let before = self.value.clone();
        let edit = control(&mut self.value);
        self.began += usize::from(edit.began);
        self.live += usize::from(edit.live);
        self.cancelled += usize::from(edit.cancelled);
        assert!(
            edit.value_changed() || self.value == before,
            "the value changed without a report"
        );
        self.steps
            .extend(self.recorder.record(edit, &before, &self.value));
    }
}

fn number(value: &[f64], spec: NumberSpec) -> Harness<Edited<Vec<f64>>> {
    let state = Edited::new(value.to_vec());
    Harness::new([300.0, 120.0], state, move |ui, state| {
        ui.add(Button::new("Before"));
        state.edit(|value| {
            NumberField::new("Width", spec)
                .default_value(Some(1.0))
                .width(120.0)
                .show(ui, value)
                .edit
        });
        ui.add(Button::new("After"));
    })
}

const NUMBER: (Role, &str) = (Role::SpinButton, "Width");

#[test]
fn one_drag_on_a_number_is_one_undo_step() {
    let mut h = number(&[2.0], NumberSpec::default().speed(0.1));
    let field = h.find(NUMBER.0, NUMBER.1);
    assert_eq!(field.value.as_deref(), Some("2"));
    let from = field.rect.center();
    h.drag(from, from + vec2(40.0, 0.0));
    assert!((h.state.value[0] - 6.0).abs() < 1e-9, "{:?}", h.state.value);
    assert_eq!(h.state.began, 1);
    assert!(h.state.live > 5, "the value has to follow the pointer");
    assert_eq!(h.state.steps.len(), 1);
    assert_eq!(h.state.steps[0].before, [2.0]);
    assert_eq!(h.find(NUMBER.0, NUMBER.1).value.as_deref(), Some("6"));
}

#[test]
fn shift_makes_a_drag_finer_and_control_coarser() {
    for (modifiers, moved) in [
        (Modifiers::NONE, 4.0),
        (Modifiers::SHIFT, 0.4),
        (Modifiers::COMMAND, 40.0),
    ] {
        let mut h = number(&[0.0], NumberSpec::default().speed(0.1));
        let from = h.find(NUMBER.0, NUMBER.1).rect.center();
        h.hold(modifiers);
        h.drag(from, from + vec2(40.0, 0.0));
        assert!((h.state.value[0] - moved).abs() < 1e-9, "{modifiers:?}");
    }
}

#[test]
fn escape_during_a_drag_brings_the_value_back() {
    let mut h = number(&[2.0], NumberSpec::default().speed(0.1));
    let from = h.find(NUMBER.0, NUMBER.1).rect.center();
    h.drag_hold(from, from + vec2(40.0, 0.0));
    assert!((h.state.value[0] - 6.0).abs() < 1e-9);
    h.key(Key::Escape);
    assert_eq!(h.state.value, [2.0]);
    assert_eq!(h.state.cancelled, 1);
    h.release();
    h.settle();
    assert_eq!(h.state.value, [2.0]);
    assert!(h.state.steps.is_empty());
}

#[test]
fn a_sum_with_units_can_be_typed() {
    let mut h = number(&[2.0], NumberSpec::length());
    h.click(NUMBER.0, NUMBER.1);
    assert_eq!(h.find(Role::TextInput, "Width").value.as_deref(), Some("2"));
    h.type_text("3ft + 4in");
    h.key(Key::Enter);
    assert!(
        (h.state.value[0] - 1.016).abs() < 1e-9,
        "{:?}",
        h.state.value
    );
    assert_eq!(h.state.steps.len(), 1);
    let field = h.find(NUMBER.0, NUMBER.1);
    assert_eq!(field.value.as_deref(), Some("1.016 m"));
    assert!(field.focused, "the keyboard stays on the field");
}

#[test]
fn a_mistake_is_explained_and_can_be_put_right() {
    let mut h = number(&[2.0], NumberSpec::length());
    h.click(NUMBER.0, NUMBER.1);
    h.type_text("3kg");
    h.key(Key::Enter);
    assert_eq!(h.state.value, [2.0]);
    let field = h.find(Role::TextInput, "Width");
    assert_eq!(field.value.as_deref(), Some("3kg"));
    assert!(
        field
            .description
            .as_deref()
            .is_some_and(|d| d.contains("“kg” is not a unit here")),
        "{field:?}"
    );
    h.key(Key::Backspace);
    h.key(Key::Backspace);
    h.type_text("cm");
    h.key(Key::Enter);
    assert!((h.state.value[0] - 0.03).abs() < 1e-12);
}

#[test]
fn shortcuts_work_again_once_a_number_is_typed() {
    let undo = Command::new("undo", "Edit", "Undo").shortcut(Shortcut::ctrl(Key::Z));
    let state = (CommandSet::new([undo]), [2.0], 0);
    let mut h = Harness::new([400.0, 200.0], state, |ui, (commands, value, undone)| {
        *undone += commands.take_shortcuts(ui.ctx()).len();
        let field = NumberField::new("Width", NumberSpec::default());
        let _ = field.show(ui, value);
    });
    h.click(NUMBER.0, NUMBER.1);
    h.type_text("5");
    h.key_with(Modifiers::COMMAND, Key::Z);
    assert_eq!(h.state.2, 0, "belongs to the text while typing");
    h.type_text("5");
    h.key(Key::Enter);
    assert!(h.find(NUMBER.0, NUMBER.1).focused);
    h.key_with(Modifiers::COMMAND, Key::Z);
    assert_eq!(h.state.2, 1);
}

#[test]
fn a_property_grid_survives_a_panel_without_room() {
    let state = [[1.0, 2.0, 3.0]];
    let mut h = Harness::new([300.0, 200.0], state, |ui, value| {
        PropertyGrid::new("Place").show(ui, |rows| {
            let _ = rows.vector("Position", value, NumberSpec::length(), None);
            rows.removable_section("Light", |rows| {
                let _ = rows.slider("Reach", &mut [0.5], NumberSpec::percent(), None);
            });
        });
    });
    for width in [40.0, 1.0, 300.0] {
        h.resize([width, 200.0]);
    }
    assert!(h.try_find(Role::Button, "Remove Light").is_some());
}

#[test]
fn escape_leaves_a_typed_number_as_it_was() {
    let mut h = number(&[2.0], NumberSpec::default());
    h.click(NUMBER.0, NUMBER.1);
    h.type_text("99");
    h.key(Key::Escape);
    assert_eq!(h.state.value, [2.0]);
    assert!(h.state.steps.is_empty());
    assert!(h.find(NUMBER.0, NUMBER.1).focused);
}

#[test]
fn the_keyboard_alone_is_enough_for_a_number() {
    let mut h = number(&[2.0], NumberSpec::default().speed(0.1));
    h.key(Key::Tab);
    h.key(Key::Tab);
    assert!(h.find(NUMBER.0, NUMBER.1).focused);
    h.key(Key::ArrowUp);
    assert!((h.state.value[0] - 3.0).abs() < 1e-9);
    h.key_with(Modifiers::SHIFT, Key::ArrowDown);
    assert!((h.state.value[0] - 2.9).abs() < 1e-9);
    assert_eq!(h.state.steps.len(), 2);
    // Typing starts at once and replaces the number.
    h.type_text("7.5");
    h.key(Key::Tab);
    assert_eq!(h.state.value, [7.5]);
    assert!(h.find(Role::Button, "After").focused, "Tab goes on");
    h.key_with(Modifiers::SHIFT, Key::Tab);
    h.key(Key::Backspace);
    assert_eq!(h.state.value, [1.0], "Backspace goes to the default");
    assert_eq!(h.state.steps.len(), 4);
}

#[test]
fn holding_an_arrow_key_is_one_step() {
    let mut h = number(&[0.0], NumberSpec::default().speed(0.1));
    h.key(Key::Tab);
    h.key(Key::Tab);
    for repeat in 0..20 {
        h.event(Event::Key {
            key: Key::ArrowUp,
            physical_key: None,
            pressed: true,
            repeat: repeat > 0,
            modifiers: Modifiers::NONE,
        });
        h.frame();
    }
    h.event(Event::Key {
        key: Key::ArrowUp,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    h.settle();
    assert!((h.state.value[0] - 20.0).abs() < 1e-9);
    assert_eq!(h.state.steps.len(), 1);
}

#[test]
fn different_values_show_as_mixed_and_move_together() {
    let mut h = number(&[1.0, 5.0], NumberSpec::default().speed(0.1));
    let field = h.find(NUMBER.0, NUMBER.1);
    assert_eq!(field.value.as_deref(), Some("Mixed values"));
    let from = field.rect.center();
    h.drag(from, from + vec2(20.0, 0.0));
    assert_eq!(h.state.value, [3.0, 7.0]);
    h.slow_click_at(from);
    h.type_text("*=2");
    h.key(Key::Enter);
    assert_eq!(h.state.value, [6.0, 14.0]);
    h.type_text("4");
    h.key(Key::Enter);
    assert_eq!(h.state.value, [4.0, 4.0]);
    assert_eq!(h.state.steps.len(), 3);
}

#[test]
fn numbers_keep_to_their_limits_and_can_be_copied_and_pasted() {
    let mut h = number(&[2.0], NumberSpec::whole().range(0.0, 10.0));
    let from = h.find(NUMBER.0, NUMBER.1).rect.center();
    h.drag(from, from + vec2(900.0, 0.0));
    assert_eq!(h.state.value, [10.0]);
    h.event(Event::Copy);
    h.settle();
    assert!(matches!(
        h.requests.last(),
        Some(studio_ui::egui::OutputCommand::CopyText(text)) if text == "10"
    ));
    h.event(Event::Paste("3".into()));
    h.settle();
    assert_eq!(h.state.value, [3.0]);
}

#[test]
fn a_screen_reader_can_set_a_number() {
    let mut h = number(&[2.0], NumberSpec::length());
    let field = h.find(NUMBER.0, NUMBER.1);
    h.accessibility_action(
        &field,
        Action::SetValue,
        Some(ActionData::NumericValue(4.5)),
    );
    assert_eq!(h.state.value, [4.5]);
    h.accessibility_action(&field, Action::Increment, None);
    assert!((h.state.value[0] - 4.6).abs() < 1e-9);
    h.accessibility_action(
        &field,
        Action::SetValue,
        Some(ActionData::Value("20 cm".into())),
    );
    assert!((h.state.value[0] - 0.2).abs() < 1e-12);
    assert_eq!(h.state.steps.len(), 3);
}

#[test]
fn a_disabled_number_does_nothing() {
    let mut h = Harness::new([200.0, 60.0], vec![1.0], |ui, value| {
        ui.add_enabled_ui(false, |ui| {
            let edit = NumberField::new("Width", NumberSpec::default())
                .show(ui, value)
                .edit;
            assert!(!edit.any());
        });
    });
    let field = h.find(NUMBER.0, NUMBER.1);
    assert!(!field.enabled);
    let at = field.rect.center();
    h.drag(at, at + vec2(50.0, 0.0));
    h.click_at(at);
    h.key(Key::Tab);
    assert_eq!(h.state, [1.0]);
    assert!(h.try_find(Role::TextInput, "Width").is_none());
}

#[test]
fn a_slider_drag_is_one_step() {
    let state = Edited::new(0.25);
    let mut h = Harness::new([300.0, 80.0], state, |ui, state| {
        state.edit(|value| slider(ui, "Opacity", value, &NumberSpec::percent(), 216.0).edit);
    });
    let rect = h.find(Role::Slider, "Opacity").rect;
    assert_eq!(h.find(Role::Slider, "Opacity").number, Some(25.0));
    // The rail is 200 points long and starts 8 points in.
    let at = |t: f32| studio_ui::pos2(rect.left() + 8.0 + 200.0 * t, rect.center().y);
    h.drag(at(0.25), at(0.75));
    assert!((h.state.value - 0.75).abs() < 0.005, "{}", h.state.value);
    assert_eq!((h.state.began, h.state.steps.len()), (1, 1));
    h.key(Key::ArrowRight);
    h.key(Key::PageDown);
    h.key(Key::Home);
    assert_eq!(h.state.value, 0.0);
    assert_eq!(h.state.steps.len(), 4);
    h.drag_hold(at(0.0), at(0.5));
    h.key(Key::Escape);
    assert_eq!(h.state.value, 0.0);
    h.release();
    h.settle();
    assert_eq!(h.state.steps.len(), 4);
}

#[test]
fn a_mixed_check_box_switches_all_on_first() {
    let state = Edited::new(vec![true, false]);
    let mut h = Harness::new([200.0, 60.0], state, |ui, state| {
        state.edit(|value| checkbox(ui, "Shadows", value).edit);
    });
    let toggled = |h: &Harness<_>| h.find(Role::CheckBox, "Shadows").toggled;
    assert_eq!(toggled(&h), Some(Toggled::Mixed));
    h.click(Role::CheckBox, "Shadows");
    assert_eq!(h.state.value, [true, true]);
    assert_eq!(toggled(&h), Some(Toggled::True));
    h.key(Key::Tab);
    h.key(Key::Space);
    assert_eq!(h.state.value, [false, false]);
    assert_eq!(h.state.steps.len(), 2);
}

#[test]
fn typing_text_is_one_step_and_escape_undoes_it() {
    let state = Edited::new("Car".to_owned());
    let mut h = Harness::new([200.0, 80.0], state, |ui, state| {
        state.edit(|value| TextField::new("Name").show(ui, value).edit);
        ui.add(Button::new("Other"));
    });
    h.click(Role::TextInput, "Name");
    h.key(Key::End);
    h.type_text(" two");
    assert_eq!(h.state.value, "Car two");
    assert!(h.state.steps.is_empty(), "not finished yet");
    h.key(Key::Enter);
    assert_eq!(h.state.steps.len(), 1);
    assert_eq!(h.state.steps[0].before, "Car");
    h.click(Role::TextInput, "Name");
    h.key(Key::End);
    h.type_text("xyz");
    h.key(Key::Escape);
    assert_eq!(h.state.value, "Car two");
    assert_eq!((h.state.cancelled, h.state.steps.len()), (1, 1));
}

#[test]
fn several_lines_are_one_step_that_ends_when_somebody_leaves() {
    let state = Edited::new("one".to_owned());
    let mut h = Harness::new([300.0, 300.0], state, |ui, state| {
        state.edit(|value| TextField::new("Code").lines(4).show(ui, value).edit);
        ui.add(Button::new("Other"));
    });
    let field = h.find(Role::MultilineTextInput, "Code").rect;
    assert!(field.height() > 60.0, "{field}");
    h.click(Role::MultilineTextInput, "Code");
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("first");
    h.key(Key::Enter);
    h.type_text("second");
    assert_eq!(h.state.value, "first\nsecond");
    assert!(h.state.steps.is_empty(), "not finished yet");
    h.key(Key::Tab);
    assert_eq!(h.state.steps.len(), 1);
    assert_eq!(h.state.steps[0].before, "one");
    h.click(Role::MultilineTextInput, "Code");
    h.type_text("xyz");
    h.key(Key::Escape);
    assert_eq!(h.state.value, "first\nsecond");
    assert_eq!((h.state.cancelled, h.state.steps.len()), (1, 1));
}

fn choices() -> Harness<Edited<Vec<usize>>> {
    Harness::new([300.0, 300.0], Edited::new(vec![1]), |ui, state| {
        state.edit(|value| {
            let options = ["Opaque", "Masked", "Transparent"];
            choice(ui, "Blend mode", &options, value, 160.0).edit
        });
    })
}

#[test]
fn a_choice_works_with_the_pointer() {
    let mut h = choices();
    let field = h.find(Role::ComboBox, "Blend mode");
    assert_eq!(field.value.as_deref(), Some("Masked"));
    assert_eq!(field.expanded, Some(false));
    h.click(Role::ComboBox, "Blend mode");
    assert_eq!(h.find(Role::ComboBox, "Blend mode").expanded, Some(true));
    assert_eq!(h.find(Role::ListBoxOption, "Masked").selected, Some(true));
    h.click(Role::ListBoxOption, "Transparent");
    assert_eq!(h.state.value, [2]);
    assert!(h.try_find(Role::ListBoxOption, "Opaque").is_none());
    assert_eq!(h.state.steps.len(), 1);
}

#[test]
fn a_choice_works_with_the_keyboard() {
    let mut h = choices();
    h.key(Key::Tab);
    h.key(Key::ArrowUp);
    assert_eq!(h.state.value, [0]);
    h.key(Key::Enter);
    assert!(
        h.find(Role::ListBoxOption, "Opaque").focused,
        "{}",
        h.tree_text()
    );
    h.key(Key::ArrowDown);
    h.key(Key::ArrowDown);
    assert!(h.find(Role::ListBoxOption, "Transparent").focused);
    h.key(Key::Enter);
    assert_eq!(h.state.value, [2]);
    assert!(h.find(Role::ComboBox, "Blend mode").focused);
    h.key(Key::Enter);
    h.key(Key::Escape);
    assert!(h.try_find(Role::ListBoxOption, "Opaque").is_none());
    assert_eq!(h.state.value, [2]);
}

fn color(spec: ColorSpec, start: [f32; 4]) -> Harness<Edited<Vec<[f32; 4]>>> {
    Harness::new(
        [400.0, 400.0],
        Edited::new(vec![start]),
        move |ui, state| {
            state.edit(|value| color_field(ui, "Paint", value, spec, 160.0).edit);
        },
    )
}

#[test]
fn a_hex_code_is_stored_as_linear_light() {
    let mut h = color(ColorSpec::default(), [0.0, 0.0, 0.0, 1.0]);
    h.click(Role::ColorWell, "Paint");
    h.click(Role::TextInput, "Hex code");
    h.key_with(Modifiers::COMMAND, Key::A);
    h.type_text("#808080");
    h.key(Key::Enter);
    let stored = h.state.value[0];
    assert!((stored[0] - 0.2159).abs() < 1e-3, "{stored:?}");
    assert_eq!(h.state.steps.len(), 1);
    let field = h.find(Role::ColorWell, "Paint");
    assert_eq!(field.value.as_deref(), Some("#808080"));
    assert_eq!(
        h.find(Role::SpinButton, "Red").value.as_deref(),
        Some("128")
    );
}

#[test]
fn dragging_in_the_picker_is_one_step_and_keeps_the_hue() {
    let start = from_hex("#C04020").expect("a colour");
    let mut h = color(ColorSpec::default(), start);
    h.click(Role::ColorWell, "Paint");
    let hue = h.find(Role::Slider, "Hue").number.expect("a hue");
    let plane = h.find(Role::Slider, "Saturation and value").rect;
    // Down to black, where the colour itself no longer has a hue.
    let bottom = plane.left_bottom() + vec2(5.0, -1.0);
    h.drag(plane.center(), bottom + vec2(0.0, 5.0));
    assert_eq!(to_hex(h.state.value[0], false), "#000000");
    assert_eq!(h.state.steps.len(), 1);
    let after = h.find(Role::Slider, "Hue").number.expect("a hue");
    assert!((hue - after).abs() < 0.5, "{hue} became {after}");
    h.drag(bottom, plane.right_top() + vec2(-1.0, 1.0));
    let c = h.state.value[0];
    assert!(c[0] > 0.95 && c[2] < c[1] && c[1] < 0.2, "{c:?}");
    assert_eq!(h.state.steps.len(), 2);
}

#[test]
fn bright_lights_keep_their_brightness() {
    let spec = ColorSpec {
        alpha: false,
        hdr: true,
    };
    let mut h = color(spec, [4.0, 2.0, 1.0, 1.0]);
    let field = h.find(Role::ColorWell, "Paint");
    assert!(
        field
            .value
            .as_deref()
            .is_some_and(|v| v.ends_with("+2.0 EV")),
        "{field:?}"
    );
    h.click(Role::ColorWell, "Paint");
    let brightness = h.find(Role::SpinButton, "Brightness");
    h.click_at(brightness.rect.center());
    h.type_text("3");
    h.key(Key::Enter);
    let c = h.state.value[0];
    assert!(
        (c[0] - 8.0).abs() < 0.05 && (c[1] - 4.0).abs() < 0.05,
        "{c:?}"
    );
}

fn commands() -> CommandSet {
    CommandSet::new([
        Command::new("open", "File", "Open").shortcut(Shortcut::ctrl(Key::O)),
        Command::new("save", "File", "Save").shortcut(Shortcut::ctrl(Key::S)),
        Command::new("save_as", "File", "Save As").shortcut(Shortcut::ctrl_shift(Key::S)),
        Command::new("export", "File", "Export Image"),
        Command::new("undo", "Edit", "Undo").enabled(false),
        Command::new("grid", "View", "Show Grid").checked(true),
        Command::new("move", "Tools", "Move")
            .icon(Icon::Move)
            .shortcut(Shortcut::plain(Key::W)),
    ])
}

struct Shell {
    commands: CommandSet,
    palette: CommandPalette,
    text: String,
    ran: Vec<&'static str>,
}

fn shell() -> Harness<Shell> {
    let state = Shell {
        commands: commands(),
        palette: CommandPalette::default(),
        text: String::new(),
        ran: Vec::new(),
    };
    use MenuEntry::{Command as Item, Separator, Submenu};
    let menus = [
        Menu::new(
            "File",
            [
                Item("open"),
                Item("save"),
                Separator,
                Submenu(Menu::new("More", [Item("save_as"), Item("export")])),
            ],
        ),
        Menu::new("View", [Item("undo"), Item("grid")]),
    ];
    Harness::new([420.0, 420.0], state, move |ui, s| {
        let ctx = ui.ctx().clone();
        s.ran.extend(s.commands.take_shortcuts(&ctx));
        s.ran.extend(menu_bar(ui, &mut s.commands, &menus));
        let items = [
            ToolbarItem::Icon("open"),
            ToolbarItem::Icon("save"),
            ToolbarItem::Separator,
            ToolbarItem::Text("move"),
        ];
        s.ran.extend(toolbar(ui, "Tools", &mut s.commands, &items));
        let field = TextField::new("Name").width(120.0).show(ui, &mut s.text);
        let _ = field.edit;
        let area = ui.add(Button::new("Canvas"));
        s.ran.extend(context_menu(
            &area,
            &mut s.commands,
            &[Item("grid"), Item("export")],
        ));
        s.ran.extend(s.palette.show(&ctx, &mut s.commands));
    })
}

#[test]
fn menus_run_commands_with_the_pointer() {
    let mut h = shell();
    h.click(Role::MenuItem, "File");
    h.click(Role::MenuItem, "Save");
    assert_eq!(h.state.ran, ["save"]);
    assert!(
        h.try_find(Role::MenuItem, "Open").is_none(),
        "the menu closes"
    );
    h.click(Role::MenuItem, "View");
    assert!(!h.find(Role::MenuItem, "Undo").enabled);
    h.click(Role::MenuItem, "Undo");
    assert_eq!(h.state.ran, ["save"], "a disabled command does not run");
}

#[test]
fn an_open_menu_changes_to_the_one_under_the_pointer() {
    let mut h = shell();
    h.click(Role::MenuItem, "File");
    let view = h.find(Role::MenuItem, "View").rect.center();
    h.move_to(view);
    h.settle();
    assert!(h.try_find(Role::MenuItemCheckBox, "Show Grid").is_some());
    assert!(h.try_find(Role::MenuItem, "Open").is_none());
}

#[test]
fn menus_work_with_the_keyboard() {
    let mut h = shell();
    h.key(Key::F10);
    assert!(h.find(Role::MenuItem, "File").focused);
    h.key(Key::Enter);
    h.key(Key::ArrowDown);
    assert!(h.find(Role::MenuItem, "Open").focused, "{}", h.tree_text());
    h.key(Key::ArrowDown);
    h.key(Key::Enter);
    assert_eq!(h.state.ran, ["save"]);

    h.key(Key::F10);
    h.key(Key::Enter);
    h.key(Key::ArrowDown);
    h.key(Key::ArrowRight);
    assert!(
        h.try_find(Role::MenuItemCheckBox, "Show Grid").is_some(),
        "Right opens the next menu\n{}",
        h.tree_text()
    );
    h.key(Key::Escape);
    assert!(h.try_find(Role::MenuItemCheckBox, "Show Grid").is_none());
}

#[test]
fn submenus_work_with_the_keyboard() {
    let mut h = shell();
    h.key(Key::F10);
    h.key(Key::Enter);
    for _ in 0..3 {
        h.key(Key::ArrowDown);
    }
    assert!(h.find(Role::MenuItem, "More").focused, "{}", h.tree_text());
    h.key(Key::ArrowRight);
    assert!(
        h.find(Role::MenuItem, "Save As").focused,
        "{}",
        h.tree_text()
    );
    h.key(Key::ArrowDown);
    h.key(Key::Enter);
    assert_eq!(h.state.ran, ["export"]);
}

#[test]
fn shortcuts_run_commands_but_not_while_typing() {
    let mut h = shell();
    h.key_with(Modifiers::COMMAND, Key::S);
    h.key_with(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
    h.key(Key::W);
    assert_eq!(h.state.ran, ["save", "save_as", "move"]);
    h.click(Role::TextInput, "Name");
    h.key(Key::W);
    h.key_with(Modifiers::COMMAND, Key::S);
    assert_eq!(h.state.ran, ["save", "save_as", "move", "save"]);
}

#[test]
fn a_right_click_opens_the_menu_of_a_thing() {
    let mut h = shell();
    let canvas = h.find(Role::Button, "Canvas").rect.center();
    h.secondary_click_at(canvas);
    h.click(Role::MenuItem, "Export Image");
    assert_eq!(h.state.ran, ["export"]);

    // With the keyboard, although the pointer is there as well.
    while !h.find(Role::Button, "Canvas").focused {
        h.key(Key::Tab);
    }
    for _ in 0..2 {
        h.key_with(Modifiers::SHIFT, Key::F10);
        assert!(h.find(Role::MenuItemCheckBox, "Show Grid").focused);
        h.key(Key::Escape);
        assert!(h.try_find(Role::MenuItem, "Export Image").is_none());
        assert!(h.find(Role::Button, "Canvas").focused, "back where it was");
    }
    h.key_with(Modifiers::SHIFT, Key::F10);
    h.key(Key::ArrowDown);
    h.key(Key::Enter);
    assert_eq!(h.state.ran, ["export", "export"]);
}

#[test]
fn the_palette_finds_commands_and_remembers_them() {
    let mut h = shell();
    h.state.palette.open();
    h.settle();
    assert!(h.find(Role::SearchInput, "Search commands").focused);
    h.type_text("exp");
    let options: Vec<_> = h
        .nodes()
        .iter()
        .filter(|n| n.role == Role::ListBoxOption)
        .map(|n| n.name.clone())
        .collect();
    assert_eq!(options, ["Export Image"]);
    h.key(Key::Enter);
    assert_eq!(h.state.ran, ["export"]);
    assert!(!h.state.palette.is_open());

    h.state.palette.open();
    h.settle();
    let first = h
        .nodes()
        .iter()
        .find(|n| n.role == Role::ListBoxOption)
        .cloned();
    assert_eq!(
        first.map(|n| n.name).as_deref(),
        Some("Export Image"),
        "used last"
    );
    h.key(Key::ArrowDown);
    h.key(Key::Enter);
    assert_eq!(h.state.ran, ["export", "open"]);
    h.state.palette.open();
    h.settle();
    h.key(Key::Escape);
    assert!(!h.state.palette.is_open());
    assert_eq!(h.state.ran.len(), 2);
}

#[test]
fn a_narrow_toolbar_moves_buttons_into_a_menu() {
    let state = (commands(), Vec::new());
    let mut h = Harness::new([80.0, 200.0], state, |ui, (commands, ran)| {
        let items = ["open", "save", "grid", "export"].map(ToolbarItem::Icon);
        ran.extend(toolbar(ui, "Tools", commands, &items));
    });
    assert!(h.try_find(Role::Button, "Open").is_some());
    assert!(h.try_find(Role::Button, "Export Image").is_none());
    h.click(Role::Button, "More tools");
    h.click(Role::MenuItem, "Export Image");
    assert_eq!(h.state.1, ["export"]);
}

fn dialog() -> Harness<(bool, Vec<Answer>, usize)> {
    Harness::new([500.0, 300.0], (true, Vec::new(), 0), |ui, state| {
        if ui.add(Button::new("Behind")).clicked() {
            state.2 += 1;
        }
        if state.0 {
            let answer =
                Dialog::new("Delete 3 objects?", &["Cancel", "Delete"]).show(ui.ctx(), |ui| {
                    ui.label("They are used in one shot.");
                });
            if let Some(answer) = answer {
                state.0 = false;
                state.1.push(answer);
            }
        }
    })
}

#[test]
fn a_dialog_has_to_be_answered_first() {
    let mut h = dialog();
    h.click(Role::Button, "Behind");
    assert_eq!(h.state.2, 0);
    assert!(h.state.0);
    for _ in 0..6 {
        h.key(Key::Tab);
        let on = h.focused().map(|n| n.name).unwrap_or_default();
        assert!(
            ["Cancel", "Delete"].contains(&on.as_str()),
            "Tab left the dialog: {on:?}"
        );
    }
    h.click(Role::Button, "Cancel");
    assert_eq!(h.state.1, [Answer::Button(0)]);
}

#[test]
fn enter_and_escape_answer_a_dialog() {
    let mut h = dialog();
    h.key(Key::Enter);
    assert_eq!(h.state.1, [Answer::Button(1)]);
    h.state.0 = true;
    h.settle();
    h.key(Key::Escape);
    assert_eq!(h.state.1, [Answer::Button(1), Answer::Dismissed]);
}

#[test]
fn after_a_dialog_the_keyboard_is_back_where_it_was() {
    let mut h = dialog();
    h.state.0 = false;
    h.settle();
    h.key(Key::Tab);
    assert_eq!(h.focused().unwrap().name, "Behind");
    for answer in [Key::Escape, Key::Enter] {
        h.state.0 = true;
        h.settle();
        assert_ne!(h.focused().map(|node| node.name).as_deref(), Some("Behind"));
        h.key(answer);
        assert!(!h.state.0);
        assert_eq!(h.focused().expect("the keyboard is lost").name, "Behind");
    }
    // Enter answered the dialog, and pressed nothing behind it.
    assert_eq!(h.state.2, 0);
}

#[test]
fn messages_go_away_except_errors() {
    let state = (Toasts::default(), Vec::new());
    let mut h = Harness::new([500.0, 400.0], state, |ui, (toasts, ran)| {
        let ctx = ui.ctx().clone();
        ran.extend(toasts.show(&ctx));
    });
    h.wait(3600.0);
    h.state.0.push(ToastKind::Success, "Saved");
    h.state.0.push(ToastKind::Error, "Disk is full");
    h.settle();
    assert!(
        h.try_find(Role::Alert, "Saved").is_some(),
        "an hour asleep does not count"
    );
    // The pointer on a message keeps it.
    let at = h.find(Role::Alert, "Saved").rect.center();
    h.move_to(at);
    h.wait(20.0);
    assert!(h.try_find(Role::Alert, "Saved").is_some());
    h.move_to(studio_ui::pos2(5.0, 5.0));
    h.wait(20.0);
    assert!(h.try_find(Role::Alert, "Saved").is_none());
    assert!(h.try_find(Role::Alert, "Disk is full").is_some());
    h.click(Role::Button, "Close message");
    assert!(h.state.0.is_empty());
    h.state
        .0
        .push_with_action(ToastKind::Info, "Deleted", "Undo", "undo");
    h.settle();
    h.click(Role::Button, "Undo");
    assert_eq!(h.state.1, ["undo"]);
    assert!(h.state.0.is_empty());
}

#[test]
fn work_in_progress_can_be_cancelled() {
    let mut h = Harness::new([300.0, 80.0], false, |ui, cancelled| {
        *cancelled |= progress(ui, "Rendering", "Frame 5 of 20", Some(0.25), true);
    });
    let bar = h.find(Role::ProgressIndicator, "Rendering");
    assert_eq!(bar.number, Some(25.0));
    assert_eq!(bar.description.as_deref(), Some("Frame 5 of 20"));
    h.key(Key::Tab);
    h.key(Key::Enter);
    assert!(h.state);
}

struct Car {
    position: Edited<Vec<[f64; 3]>>,
    texture: Edited<Vec<Option<String>>>,
    filter: String,
}

fn grid() -> Harness<Car> {
    let state = Car {
        position: Edited::new(vec![[1.0, 2.0, 3.0], [1.0, 5.0, 3.0]]),
        texture: Edited::new(vec![None]),
        filter: String::new(),
    };
    Harness::new([420.0, 420.0], state, |ui, car| {
        let drag = ui.add(Button::new("tyre.png").min_width(90.0));
        let drag = drag.interact(studio_ui::Sense::drag());
        drag.dnd_set_drag_payload(AssetDrag {
            kind: "texture".into(),
            path: "cars/tyre.png".into(),
        });
        let filter = car.filter.clone();
        PropertyGrid::new("Properties")
            .filter(&filter)
            .show(ui, |rows| {
                rows.section("Transform", |rows| {
                    car.position.edit(|value| {
                        rows.vector("Position", value, NumberSpec::length(), Some([0.0; 3]))
                    });
                });
                rows.section("Material", |rows| {
                    car.texture.edit(|value| {
                        let spec = AssetSpec {
                            kind: "texture",
                            icon: Icon::Image,
                            available: &["cars/paint.png", "cars/tyre.png", "sky/noon.exr"],
                        };
                        rows.asset("Texture", value, spec)
                    });
                });
            });
    })
}

#[test]
fn one_axis_of_several_objects_can_be_changed() {
    let mut h = grid();
    let value = |h: &Harness<Car>, name| h.find(Role::SpinButton, name).value;
    assert_eq!(value(&h, "Position X").as_deref(), Some("1 m"));
    assert_eq!(value(&h, "Position Y").as_deref(), Some("Mixed values"));
    h.click(Role::SpinButton, "Position Y");
    h.type_text("4");
    h.key(Key::Enter);
    assert_eq!(h.state.position.value, [[1.0, 4.0, 3.0], [1.0, 4.0, 3.0]]);
    assert_eq!(h.state.position.steps.len(), 1);
    h.click(Role::Button, "Reset Position");
    assert_eq!(h.state.position.value, [[0.0; 3]; 2]);
    assert_eq!(h.state.position.steps.len(), 2);
    assert!(h.try_find(Role::Button, "Reset Position").is_none());
}

#[test]
fn properties_can_be_filtered_and_folded() {
    let mut h = grid();
    h.click(Role::DisclosureTriangle, "Transform");
    assert!(h.try_find(Role::SpinButton, "Position X").is_none());
    h.state.filter = "posi".into();
    h.settle();
    assert!(
        h.try_find(Role::SpinButton, "Position X").is_some(),
        "a filter opens sections"
    );
    assert!(h.try_find(Role::ComboBox, "Texture").is_none());
}

#[test]
fn an_asset_can_be_dropped_searched_and_cleared() {
    let mut h = grid();
    let from = h.find(Role::Button, "tyre.png").rect.center();
    let slot = h.find(Role::ComboBox, "Texture").rect.center();
    h.drag(from, slot);
    assert_eq!(h.state.texture.value, [Some("cars/tyre.png".to_owned())]);
    h.click(Role::Button, "Clear Texture");
    assert_eq!(h.state.texture.value, [None]);
    h.slow_click_at(slot);
    h.type_text("noon");
    h.key(Key::Enter);
    assert_eq!(h.state.texture.value, [Some("sky/noon.exr".to_owned())]);
    assert_eq!(h.state.texture.steps.len(), 3);
}

#[test]
fn every_control_has_a_name() {
    for h in [&shell().nodes().to_vec(), &grid().nodes().to_vec()] {
        for node in h {
            assert!(
                !studio_ui::egui::accessibility::is_input(node.role) || !node.name.is_empty(),
                "{node:?}"
            );
        }
    }
}

#[test]
fn property_rows_line_up() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let mut h = Harness::with([317.0, 400.0], scale, Theme::Dark, (), |ui, ()| {
            PropertyGrid::new("Properties").show(ui, |rows| {
                for at in 0..5 {
                    let name = format!("Position {at}");
                    let spec = NumberSpec::length();
                    let _ = rows.vector(&name, &mut [[1.0, 2.0, 3.0]], spec, Some([0.0; 3]));
                    let name = format!("Switch {at}");
                    let _ = rows.toggle(&name, &mut [true], Some(false));
                    let name = format!("Power {at}");
                    let _ = rows.number(&name, &mut [1.0], spec, Some(0.0));
                }
            });
        });
        h.settle();
        let left = |role, name: String| h.find(role, &name).rect.left();
        for at in 0..5 {
            for (role, name, first) in [
                (Role::SpinButton, format!("Position {at} X"), "Position 0 X"),
                (Role::SpinButton, format!("Position {at} Z"), "Position 0 Z"),
                (Role::SpinButton, format!("Power {at}"), "Position 0 X"),
                (
                    Role::Button,
                    format!("Reset Position {at}"),
                    "Reset Position 0",
                ),
                (
                    Role::Button,
                    format!("Reset Switch {at}"),
                    "Reset Position 0",
                ),
                (
                    Role::Button,
                    format!("Reset Power {at}"),
                    "Reset Position 0",
                ),
            ] {
                assert_eq!(left(role, name.clone()), left(role, first.into()), "{name}");
            }
        }
    }
}

#[test]
fn a_text_field_is_as_wide_as_asked() {
    let mut text = String::new();
    let mut h = Harness::new([300.0, 100.0], (), move |ui, ()| {
        ui.horizontal(|ui| {
            let _ = TextField::new("Plain").width(120.0).show(ui, &mut text);
            let search = TextField::new("Search").icon(Icon::Search);
            let _ = search.width(140.0).show(ui, &mut text);
        });
    });
    h.settle();
    assert_eq!(h.find(Role::TextInput, "Plain").rect.width(), 120.0);
    assert_eq!(h.find(Role::TextInput, "Search").rect.width(), 140.0);
}

#[test]
fn a_menu_shows_in_the_frame_that_opens_it() {
    let state = CommandSet::new([Command::new("cut", "Edit", "Cut")]);
    let menus = [Menu::new("Edit", vec![MenuEntry::Command("cut")])];
    let mut h = Harness::new([300.0, 200.0], state, move |ui, commands| {
        let _ = menu_bar(ui, commands, &menus);
    });
    let title = h.find(Role::MenuItem, "Edit").rect;
    h.move_to(title.center());
    h.press();
    // The title itself changes, too, so only what is below it counts.
    let below = |h: &Harness<CommandSet>| {
        let top = title.bottom() as usize + 4;
        h.image().crop(0, top, 300, 200)
    };
    let before = below(&h);
    assert!(h.try_find(Role::MenuItem, "Cut").is_none());
    h.release();
    assert!(before != below(&h), "one frame after the click");
    assert!(h.try_find(Role::MenuItem, "Cut").is_some());
}

#[test]
fn a_game_gets_each_event_once_although_a_popup_opens() {
    let state = (CommandSet::new([Command::new("cut", "Edit", "Cut")]), 0, 0);
    let menus = [Menu::new("Edit", vec![MenuEntry::Command("cut")])];
    let mut h = Harness::new(
        [300.0, 200.0],
        state,
        move |ui, (commands, runs, events)| {
            *runs += 1;
            *events += window_events(ui.ctx()).len();
            let _ = menu_bar(ui, commands, &menus);
        },
    );
    h.move_to(h.find(Role::MenuItem, "Edit").rect.center());
    h.press();
    let before = h.state.1;
    h.window_event(EventKind::Key {
        code: 30,
        down: true,
    });
    h.release();
    assert_eq!(
        h.state.1 - before,
        2,
        "once to measure the menu, once to show it"
    );
    assert_eq!(h.state.2, 1);
}

#[test]
fn the_dots_of_a_board_look_like_single_squares() {
    let area = Rect::from_min_max(pos2(10.0, 7.0), pos2(190.0, 93.0));
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let theme = Theme::Dark;
        let mut kept = Harness::with(
            [200.0, 100.0],
            scale,
            theme,
            Board::default(),
            move |ui, board| {
                board.dots(ui.painter(), area, Palette::of(ui), 32.0);
            },
        );
        let all = Rect::from_center_size(Pos2::ZERO, vec2(100.0, 40.0));
        for step in 0..4 {
            // Another zoom each time, and with it other places of the dots.
            let all = all.translate(vec2(step as f32 * 3.3, step as f32 * 1.7));
            kept.state.frame(area, all.expand(step as f32 * 21.0));
            kept.frame();
            let board = kept.state.clone();
            let single = Harness::with([200.0, 100.0], scale, theme, (), move |ui, ()| {
                let spacing = 32.0 * board.zoom();
                let spacing = if spacing < 18.0 {
                    spacing * 2.0
                } else {
                    spacing
                };
                let step = spacing / board.zoom();
                let first = board.to_board(area, area.min) / step;
                let first = pos2(first.x.floor(), first.y.floor()) * step;
                let start = board.to_screen(area, first);
                let color = Palette::of(ui).border.gamma_multiply(0.8);
                for x in 0..(area.width() / spacing) as usize + 2 {
                    for y in 0..(area.height() / spacing) as usize + 2 {
                        let at = start + vec2(x as f32, y as f32) * spacing;
                        let dot = Rect::from_center_size(at, vec2(1.5, 1.5));
                        ui.painter().rect_filled(dot, 0.0, color);
                    }
                }
            });
            assert!(kept.image() == single.image(), "scale {scale}, step {step}");
        }
    }
}

/// The pointer rests for a while before a tip comes, so it is not worth a second run of the frame.
#[test]
fn a_tip_comes_without_a_second_run_of_a_frame() {
    let mut h = Harness::new([300.0, 200.0], 0, |ui, runs| {
        *runs += 1;
        let _ = ui.add(Button::icon_only(Icon::Plus, "Add Something"));
    });
    h.move_to(h.find(Role::Button, "Add Something").rect.center());
    let without = h.image().clone();
    for _ in 0..90 {
        let before = h.state;
        h.frame();
        assert_eq!(h.state - before, 1);
    }
    assert!(without != *h.image(), "the tip shows");
}

#[test]
fn names_in_a_property_grid_stay_beside_their_controls() {
    let mut h = Harness::new([320.0, 200.0], 0.0, |ui, value| {
        PropertyGrid::new("Properties").show(ui, |rows| {
            let mut values = [*value];
            let _ = rows.number("Reach", &mut values, NumberSpec::default(), None);
            *value = values[0];
        });
    });
    let names = |h: &mut Harness<f64>, width: f32| {
        h.resize([width, 200.0]);
        h.settle();
        h.find(Role::SpinButton, "Reach").rect.left()
    };
    assert!(names(&mut h, 900.0) <= 212.0, "near in a wide panel");
    let narrow = names(&mut h, 230.0);
    assert!((80.0..=108.0).contains(&narrow), "{narrow}");
    // Three numbers beside each other need the room more than the names do.
    let tiny = names(&mut h, 180.0);
    assert!(tiny <= 180.0 * 0.36 + 10.0, "{tiny}");
    let narrow = names(&mut h, 230.0);
    // Where somebody put the line, it stays.
    let line = h.find(Role::Splitter, "Name column width").rect.center();
    h.drag(line, line + vec2(30.0, 0.0));
    let moved = h.find(Role::SpinButton, "Reach").rect.left();
    // The first step of the pointer only shows that it is no click.
    assert!(
        (26.0..=31.0).contains(&(moved - narrow)),
        "{narrow} to {moved}"
    );
    assert_eq!(names(&mut h, 230.0), moved);
}
