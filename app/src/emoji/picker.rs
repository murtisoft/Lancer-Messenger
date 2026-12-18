//! Emoji picker data for the UI: category tabs plus the cells of the selected tab. Cells are created
//! empty and only the rows in view are rendered (`emoji-rows-visible`). Without an emoji font the
//! tabs stay empty and `ChatView` keeps its plain Unicode grid.

use std::cell::RefCell;
use std::rc::Rc;

use slint::{Image, Model, ModelRc, VecModel};

use super::{catalog, icons, render, to_slint};
use crate::{EmojiCell, MainWindow};

/// Columns of the grid (`ChatView.cols`).
const COLS: usize = 8;
const TAB_PX: u32 = 18;
const CELL_PX: u32 = 24;
/// Rows rendered when a tab opens (the grid shows 6).
const FIRST_ROWS: usize = 7;

struct State {
    cats: Vec<catalog::Category>,
    tab: usize,
    cells: Rc<VecModel<EmojiCell>>,
    done: Vec<bool>,
}

fn render_image(cluster: &str, px: u32) -> Option<Image> {
    render::render_icon(cluster, px).as_ref().map(to_slint)
}

fn tab_image(icon: &str) -> Image {
    // A text-style symbol (heart) may need the emoji presentation selector.
    let with_vs16 = format!("{icon}\u{FE0F}");
    render_image(icon, TAB_PX).or_else(|| render_image(&with_vs16, TAB_PX)).unwrap_or_default()
}

impl State {
    /// Render the cells of grid rows `first..=last` that are still empty.
    fn render_rows(&mut self, first: usize, last: usize) {
        let Some(cat) = self.cats.get(self.tab) else { return };
        let from = first * COLS;
        let to = ((last + 1) * COLS).min(cat.emojis.len());
        for i in from..to {
            if self.done.get(i).copied().unwrap_or(true) {
                continue;
            }
            self.done[i] = true;
            if let Some(image) = render_image(cat.emojis[i], CELL_PX) {
                if let Some(mut cell) = self.cells.row_data(i) {
                    cell.image = image;
                    self.cells.set_row_data(i, cell);
                }
            }
        }
    }

    /// Fill the cell model with the emoji of tab `tab` (empty images) and render the first rows.
    fn select(&mut self, tab: usize) {
        if self.cats.is_empty() {
            return;
        }
        self.tab = tab.min(self.cats.len() - 1);
        // Leave out emoji newer than the system font: they would be empty cells.
        render::with(|r| self.cats[self.tab].emojis.retain(|e| r.supports(e)));
        let emojis = &self.cats[self.tab].emojis;
        self.done = vec![false; emojis.len()];
        let cells: Vec<EmojiCell> =
            emojis.iter().map(|e| EmojiCell { image: Image::default(), text: (*e).into() }).collect();
        self.cells.set_vec(cells);
        self.render_rows(0, FIRST_ROWS - 1);
    }
}

/// Hook the picker up. Does nothing (the Unicode fallback stays) when there is no emoji font.
pub fn wire(ui: &MainWindow) {
    if render::render(icons::misc::PROBE, TAB_PX).is_none() {
        return;
    }
    let cats = catalog::categories();
    let tabs: Vec<EmojiCell> =
        cats.iter().map(|c| EmojiCell { image: tab_image(c.icon), text: c.label.into() }).collect();
    let cells = Rc::new(VecModel::default());
    ui.set_emoji_tabs(ModelRc::from(Rc::new(VecModel::from(tabs))));
    ui.set_emoji_cells(ModelRc::from(cells.clone()));

    let state = Rc::new(RefCell::new(State { cats, tab: 0, cells, done: Vec::new() }));
    state.borrow_mut().select(0);

    ui.on_emoji_category({
        let state = state.clone();
        move |i| state.borrow_mut().select(i.max(0) as usize)
    });
    ui.on_emoji_rows_visible(move |first, last| {
        if last >= first {
            state.borrow_mut().render_rows(first.max(0) as usize, last as usize);
        }
    });
}
