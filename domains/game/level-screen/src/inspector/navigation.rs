//! Properties of navigation: walkers, links and volumes, and for the level its walker sizes and
//! area types.

use game_editor::level_edit::WALKER_SIZE;
use game_editor::session::Session;
use live_link::level_document::{MAX_NAV_SIZES, NAV_GROUND, NavSize, WorldSettings};
use studio_ui::controls::button::Button;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::Rows;
use studio_ui::{Edit, Ui};

use super::{Steps, Work, from_zero, tidy};

/// The most that a speed may be.
const FASTEST: f64 = 1000.0;

/// What a walker size without a name is called in a list.
const DEFAULT_SIZE: &str = "Default";

fn above_zero(spec: NumberSpec) -> NumberSpec {
    spec.range(0.001, FASTEST)
}

/// The area types to choose from: ordinary ground, then those of the level.
fn areas(work: &Work<'_>) -> Vec<String> {
    let world = &work.session.editor.level().world;
    let named = world.nav_areas.keys().filter(|name| *name != NAV_GROUND);
    std::iter::once(NAV_GROUND.to_owned())
        .chain(named.cloned())
        .collect()
}

pub fn walker(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let speed = above_zero(NumberSpec::default());
    work.number(rows, "Speed", speed, None, |c| {
        Some(&mut c.walker.as_mut()?.speed)
    });
    work.number(rows, "Acceleration", speed, None, |c| {
        Some(&mut c.walker.as_mut()?.acceleration)
    });
    let before = work.values(|c| Some(f64::from(c.walker.as_ref()?.priority)));
    let mut after = before.clone();
    let whole = NumberSpec::default().range(0.0, 255.0).decimals(0, 0);
    let edit = rows.number("Priority", &mut after, whole, None);
    work.apply("Priority", edit, |at, parts| {
        if after[at] != before[at]
            && let Some(walker) = &mut parts.walker
        {
            walker.priority = after[at] as u8;
        }
    });
    let sizes: Vec<Option<String>> = (work.session.editor.level().world.navigation.iter())
        .map(|size| size.name.clone())
        .collect();
    let names: Vec<&str> = (sizes.iter())
        .map(|name| name.as_deref().unwrap_or(DEFAULT_SIZE))
        .collect();
    let place = |name: &Option<String>| match name {
        None => 0,
        Some(name) => sizes
            .iter()
            .position(|size| size.as_ref() == Some(name))
            .unwrap_or(0),
    };
    work.choice(
        rows,
        "Walker size",
        &names,
        |c| c.walker.as_ref().map_or(0, |walker| place(&walker.size)),
        |parts, chosen| {
            if let Some(walker) = &mut parts.walker {
                // The first is what a walker takes that names none.
                walker.size = sizes.get(chosen).cloned().flatten().filter(|_| chosen > 0);
            }
        },
    );
}

pub fn link(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    work.vector(rows, "Leads to", NumberSpec::length(), None, |c| {
        Some(&mut c.nav_link.as_mut()?.end)
    });
    work.toggle(rows, "One way", |c| Some(&mut c.nav_link.as_mut()?.one_way));
    let names = areas(work);
    let options: Vec<&str> = names.iter().map(String::as_str).collect();
    work.choice(
        rows,
        "Area type",
        &options,
        |c| {
            let area = c.nav_link.as_ref().and_then(|link| link.area.as_ref());
            area.and_then(|area| names.iter().position(|name| name == area))
                .unwrap_or(0)
        },
        |parts, chosen| {
            if let Some(link) = &mut parts.nav_link {
                link.area = names.get(chosen).cloned().filter(|_| chosen > 0);
            }
        },
    );
    let cost = from_zero(NumberSpec::default()).range(0.0, 1.0e6);
    work.number(rows, "Extra cost", cost, Some(0.0), |c| {
        Some(&mut c.nav_link.as_mut()?.cost)
    });
}

pub fn volume(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let size = above_zero(NumberSpec::length());
    work.vector(rows, "Box", size, None, |c| {
        Some(&mut c.nav_volume.as_mut()?.size)
    });
    let names = areas(work);
    let mut options = vec!["Blocked"];
    options.extend(names.iter().map(String::as_str));
    work.choice(
        rows,
        "Ground inside",
        &options,
        |c| {
            let area = c
                .nav_volume
                .as_ref()
                .and_then(|volume| volume.area.as_ref());
            area.and_then(|area| names.iter().position(|name| name == area))
                .map_or(0, |at| at + 1)
        },
        |parts, chosen| {
            if let Some(volume) = &mut parts.nav_volume {
                volume.area = chosen.checked_sub(1).and_then(|at| names.get(at).cloned());
            }
        },
    );
}

/// The settings of the level.
struct Level<'a> {
    session: &'a mut Session,
    steps: &'a mut Steps,
}

impl Level<'_> {
    fn now(&self) -> &WorldSettings {
        &self.session.editor.level().world
    }

    fn apply(&mut self, label: &str, edit: Edit, change: impl FnOnce(&mut WorldSettings)) {
        self.steps.apply(self.session, edit, |session, token| {
            session.editor.edit_live(label, token, |tx| {
                change(tx.world());
                Ok(())
            })
        });
    }

    fn size_number(
        &mut self,
        rows: &mut Rows<'_, '_>,
        index: usize,
        name: &str,
        spec: NumberSpec,
        field: fn(&mut NavSize) -> &mut f32,
    ) {
        let Some(mut size) = self.now().navigation.get(index).cloned() else {
            return;
        };
        let mut number = [tidy(*field(&mut size))];
        let edit = rows.number(name, &mut number, spec, None);
        self.apply(name, edit, |world| {
            if let Some(size) = world.navigation.get_mut(index) {
                *field(size) = number[0] as f32;
            }
        });
    }

    fn size(&mut self, rows: &mut Rows<'_, '_>, index: usize) {
        let Some(size) = self.now().navigation.get(index).cloned() else {
            return;
        };
        // Refused while walkers use the old name.
        let mut name = [size.name.clone().unwrap_or_default()];
        let edit = rows.whole_text("Size name", &mut name);
        self.apply("Rename Walker Size", edit, |world| {
            let name = name[0].trim();
            world.navigation[index].name = (!name.is_empty()).then(|| name.to_owned());
        });
        let length = NumberSpec::length();
        self.size_number(rows, index, "Radius", length.range(0.05, 10.0), |s| {
            &mut s.radius
        });
        self.size_number(rows, index, "Height", length.range(0.1, 100.0), |s| {
            &mut s.height
        });
        self.size_number(rows, index, "Step up", length.range(0.0, 100.0), |s| {
            &mut s.climb
        });
        let degrees = NumberSpec::default().range(0.0, 89.0);
        self.size_number(rows, index, "Steepest slope", degrees, |s| &mut s.slope);
        let mut own = [size.cell.is_some()];
        let edit = rows.toggle("Own cell size", &mut own, None);
        self.apply("Cell Size", edit, |world| {
            world.navigation[index].cell = own[0].then(|| size.cell_size());
        });
        if size.cell.is_some() {
            let mut number = [tidy(size.cell_size())];
            let fine = length.range(0.05, 1.0);
            let edit = rows.number("Cell size", &mut number, fine, None);
            self.apply("Cell Size", edit, |world| {
                world.navigation[index].cell = Some(number[0] as f32);
            });
        }
        if index > 0 && button(rows, "", "Remove this size") {
            self.apply("Remove Walker Size", Edit::INSTANT, |world| {
                world.navigation.remove(index);
            });
        }
    }

    fn area_types(&mut self, rows: &mut Rows<'_, '_>) {
        let areas: Vec<(String, f32)> = (self.now().nav_areas.iter())
            .map(|(name, &cost)| (name.clone(), cost))
            .collect();
        for (name, cost) in areas {
            let row = format!("Cost of {name}");
            let mut number = [tidy(cost)];
            let spec = NumberSpec::default().range(1.0, 1000.0);
            let edit = rows.number(&row, &mut number, spec, None);
            self.apply(&row, edit, |world| {
                world.nav_areas.insert(name.clone(), number[0] as f32);
            });
            if button(rows, &name, &format!("Remove {name}")) {
                self.apply("Remove Area Type", Edit::INSTANT, |world| {
                    world.nav_areas.remove(&name);
                });
            }
        }
        let mut new = [String::new()];
        let edit = rows.whole_text("New area type", &mut new);
        let name = new[0].trim().to_owned();
        if !name.is_empty() {
            self.apply("Add Area Type", edit, |world| {
                world.nav_areas.entry(name).or_insert(1.0);
            });
        }
    }
}

fn button(rows: &mut Rows<'_, '_>, row: &str, title: &str) -> bool {
    let pressed = rows.row(row, None, |ui: &mut Ui, _, _| {
        ui.add(Button::new(title)).clicked()
    });
    pressed.is_some_and(|(pressed, _)| pressed)
}

pub fn settings(rows: &mut Rows<'_, '_>, session: &mut Session, steps: &mut Steps) {
    let mut level = Level { session, steps };
    rows.section("Navigation", |rows| {
        let mut on = [!level.now().navigation.is_empty()];
        let edit = rows.toggle("Walkable", &mut on, None);
        level.apply("Navigation", edit, |world| {
            if on[0] {
                world.navigation = vec![WALKER_SIZE];
            } else {
                world.navigation.clear();
                world.nav_areas.clear();
            }
        });
    });
    let sizes: Vec<Option<String>> = (level.now().navigation.iter())
        .map(|size| size.name.clone())
        .collect();
    if sizes.is_empty() {
        return;
    }
    for (index, name) in sizes.iter().enumerate() {
        let title = match name {
            None if index == 0 => "Walker Size".to_owned(),
            name => format!("Walker Size {}", name.as_deref().unwrap_or_default()),
        };
        rows.section(&title, |rows| level.size(rows, index));
    }
    rows.section("Area Types", |rows| level.area_types(rows));
    if sizes.len() < MAX_NAV_SIZES {
        rows.section("More Sizes", |rows| {
            if button(rows, "", "Add walker size") {
                level.apply("Add Walker Size", Edit::INSTANT, |world| {
                    let taken = |name: &str| {
                        let sizes = world.navigation.iter();
                        sizes
                            .filter_map(|size| size.name.as_deref())
                            .any(|n| n == name)
                    };
                    let name = (2..).map(|n| format!("size_{n}")).find(|name| !taken(name));
                    let mut size = world.navigation.first().cloned().unwrap_or(WALKER_SIZE);
                    size.name = name;
                    world.navigation.push(size);
                });
            }
        });
    }
}
