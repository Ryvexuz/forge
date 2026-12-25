//! Texts and menus that scripts put on the screen, as plain data for whatever draws them.

use std::collections::BTreeMap;

use game_script::{Menu, ScreenText};

const TITLE_SIZE: f32 = 0.07;
const ITEM_SIZE: f32 = 0.05;
/// Height of a menu row in line heights.
const ROW: f32 = 1.6;
const PLAIN: [f32; 4] = [1.0, 1.0, 1.0, 0.8];
const CHOSEN: [f32; 4] = [1.0, 0.85, 0.35, 1.0];

/// One line of text. Positions are shares of the screen from the top left corner.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    pub x: f32,
    /// Top of the line.
    pub y: f32,
    /// Height as a share of the screen height.
    pub size: f32,
    pub color: [f32; 4],
    /// `x` is the middle of the line instead of its start.
    pub centered: bool,
}

/// What a menu says when the player picks something. Counted from 1, as scripts do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub menu: String,
    pub number: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Screen {
    texts: BTreeMap<String, ScreenText>,
    /// The last one is in front and gets the input.
    menus: Vec<OpenMenu>,
}

#[derive(Clone, Debug, PartialEq)]
struct OpenMenu {
    id: String,
    menu: Menu,
    chosen: usize,
}

impl Screen {
    pub fn show_text(&mut self, id: &str, text: ScreenText) {
        self.texts.insert(id.to_owned(), text);
    }

    pub fn clear_text(&mut self, id: Option<&str>) {
        match id {
            Some(id) => {
                self.texts.remove(id);
            }
            None => self.texts.clear(),
        }
    }

    pub fn text(&self, id: &str) -> Option<&ScreenText> {
        self.texts.get(id)
    }

    /// Opens a menu in front of the others. One that is open already keeps its place and choice.
    pub fn show_menu(&mut self, id: &str, menu: Menu) {
        match self.menus.iter_mut().find(|open| open.id == id) {
            Some(open) => {
                open.chosen = open.chosen.min(menu.items.len().saturating_sub(1));
                open.menu = menu;
            }
            None => self.menus.push(OpenMenu {
                id: id.to_owned(),
                menu,
                chosen: 0,
            }),
        }
    }

    pub fn close_menu(&mut self, id: &str) {
        self.menus.retain(|open| open.id != id);
    }

    /// The menu in front.
    pub fn menu(&self) -> Option<(&str, &Menu)> {
        self.menus.last().map(|open| (open.id.as_str(), &open.menu))
    }

    /// Moves the choice of the menu in front up (-1) or down (1), around the ends.
    pub fn move_choice(&mut self, by: isize) {
        if let Some(open) = self.menus.last_mut()
            && !open.menu.items.is_empty()
        {
            let count = open.menu.items.len() as isize;
            open.chosen = (open.chosen as isize + by).rem_euclid(count) as usize;
        }
    }

    /// Points at the item under a place on the screen and returns whether there is one.
    pub fn point_at(&mut self, x: f32, y: f32) -> bool {
        let Some(open) = self.menus.last_mut() else {
            return false;
        };
        let row = ((y - first_item(&open.menu)) / (ITEM_SIZE * ROW)).floor();
        let inside = (0.2..=0.8).contains(&x) && row >= 0.0 && row < open.menu.items.len() as f32;
        if inside {
            open.chosen = row as usize;
        }
        inside
    }

    /// Picks the chosen item of the menu in front. The menu stays until a script closes it.
    pub fn accept(&self) -> Option<Choice> {
        let open = self.menus.last()?;
        open.menu.items.get(open.chosen)?;
        Some(Choice {
            menu: open.id.clone(),
            number: open.chosen + 1,
        })
    }

    /// Everything to draw, back to front.
    pub fn lines(&self) -> Vec<Line> {
        let texts = self.texts.values().map(|text| Line {
            text: text.text.clone(),
            x: text.x,
            y: text.y,
            size: text.size,
            color: text.color,
            centered: false,
        });
        let mut out: Vec<Line> = texts.collect();
        // Menus behind the front one would only be in the way.
        if let Some(open) = self.menus.last() {
            let line = |text: &str, y, size, color| Line {
                text: text.to_owned(),
                x: 0.5,
                y,
                size,
                color,
                centered: true,
            };
            let first = first_item(&open.menu);
            let title = first - TITLE_SIZE * ROW;
            out.push(line(&open.menu.title, title, TITLE_SIZE, [1.0; 4]));
            for (row, item) in open.menu.items.iter().enumerate() {
                let color = if row == open.chosen { CHOSEN } else { PLAIN };
                // The row is taller than the text, which sits in its middle.
                let y = first + ITEM_SIZE * (row as f32 * ROW + (ROW - 1.0) / 2.0);
                out.push(line(item, y, ITEM_SIZE, color));
            }
        }
        out
    }
}

/// Top of the first item row, so that title and items together are centred.
fn first_item(menu: &Menu) -> f32 {
    let items = menu.items.len() as f32 * ITEM_SIZE * ROW;
    0.5 + (TITLE_SIZE * ROW - items) / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(items: &[&str]) -> Menu {
        Menu {
            title: "Paused".into(),
            items: items.iter().map(|item| (*item).to_owned()).collect(),
        }
    }

    #[test]
    fn the_menu_in_front_gets_the_input() {
        let mut screen = Screen::default();
        assert_eq!(screen.accept(), None);
        screen.show_menu("pause", menu(&["Go on", "Restart", "Quit"]));
        screen.move_choice(-1);
        let choice = |menu: &str, number| {
            Some(Choice {
                menu: menu.into(),
                number,
            })
        };
        assert_eq!(screen.accept(), choice("pause", 3));
        screen.show_menu("sure", menu(&["Yes"]));
        assert_eq!(screen.accept(), choice("sure", 1));
        // Refreshing the one behind neither raises it nor leaves its choice out of range.
        screen.show_menu("pause", menu(&["Go on", "Restart"]));
        assert_eq!(screen.menu().unwrap().0, "sure");
        screen.close_menu("sure");
        assert_eq!(screen.accept(), choice("pause", 2));
        screen.show_menu("pause", menu(&[]));
        screen.move_choice(1);
        assert_eq!(screen.accept(), None);
    }

    #[test]
    fn pointing_finds_the_item_that_is_drawn_there() {
        let mut screen = Screen::default();
        screen.show_menu("pause", menu(&["Go on", "Restart", "Quit"]));
        let lines = screen.lines();
        assert_eq!(lines.len(), 4);
        for (number, line) in lines[1..].iter().enumerate() {
            assert!(screen.point_at(line.x, line.y + line.size / 2.0));
            assert_eq!(screen.accept().unwrap().number, number + 1);
            assert_eq!(screen.lines()[number + 1].color, CHOSEN);
        }
        assert!(!screen.point_at(0.5, lines[0].y));
        assert!(!screen.point_at(0.05, lines[1].y));
        assert_eq!(screen.accept().unwrap().number, 3);
    }
}
