//! Emoji picker data for the UI: category tabs plus the cells of the selected tab. Cells are created
//! empty and only the cells in view are rendered (`emoji-cells-visible`). Without an emoji font the
//! tabs stay empty and `ChatView` disables the picker button.

use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};

use super::{catalog, icons, render, to_slint};
use crate::{EmojiCell, MainWindow};

/// Logical sizes of the tab and cell images (`ChatView`); they are drawn at these times the scale.
const TAB_SIZE: f32 = 20.0;
const CELL_SIZE: f32 = 24.0;
/// Cells rendered when a tab opens: more than the grid ever shows.
const FIRST_CELLS: usize = 56;

struct State {
    cats: Vec<catalog::Category>,
    tab: usize,
    cells: Rc<VecModel<EmojiCell>>,
    done: Vec<bool>,
    tabs: Rc<VecModel<EmojiCell>>,
    scale: f32,
}

thread_local! {
    /// The wired picker, for `rescale`.
    static WIRED: RefCell<Option<Rc<RefCell<State>>>> = const { RefCell::new(None) };
}

fn physical(size: f32, scale: f32) -> u32 {
    (size * scale).round().max(1.0) as u32
}

fn render_image(cluster: &str, px: u32) -> Option<Image> {
    render::render_icon(cluster, px).as_ref().map(to_slint)
}

fn tab_image(icon: &str, px: u32) -> Image {
    // A text-style symbol (heart) may need the emoji presentation selector.
    let with_vs16 = format!("{icon}\u{FE0F}");
    render_image(icon, px).or_else(|| render_image(&with_vs16, px)).unwrap_or_default()
}

impl State {
    /// Render the cells `first..=last` that are still empty.
    fn render_cells(&mut self, first: usize, last: usize) {
        let to = (last + 1).min(self.done.len());
        for i in first..to {
            if self.done.get(i).copied().unwrap_or(true) {
                continue;
            }
            self.done[i] = true;
            self.draw_cell(i);
        }
    }

    fn draw_cell(&self, i: usize) {
        let Some(&emoji) = self.cats.get(self.tab).and_then(|c| c.emojis.get(i)) else { return };
        if let Some(image) = render_image(emoji, physical(CELL_SIZE, self.scale)) {
            if let Some(mut cell) = self.cells.row_data(i) {
                cell.image = image;
                self.cells.set_row_data(i, cell);
            }
        }
    }

    fn draw_tabs(&self) {
        for (i, cat) in self.cats.iter().enumerate() {
            if let Some(mut tab) = self.tabs.row_data(i) {
                tab.image = tab_image(cat.icon, physical(TAB_SIZE, self.scale));
                self.tabs.set_row_data(i, tab);
            }
        }
    }

    /// Fill the cell model with the emoji of tab `tab` (empty images) and render the first ones.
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
        self.render_cells(0, FIRST_CELLS - 1);
    }
}

/// Redraw the tabs and the cells drawn so far for a new window scale.
pub fn rescale(scale: f32) {
    let Some(state) = WIRED.with(|w| w.borrow().clone()) else { return };
    let mut state = state.borrow_mut();
    state.scale = scale;
    state.draw_tabs();
    for i in 0..state.done.len() {
        if state.done[i] {
            state.draw_cell(i);
        }
    }
}

/// Hook the picker up. Does nothing when there is no emoji font.
pub fn wire(ui: &MainWindow) {
    if render::render(icons::misc::PROBE, physical(TAB_SIZE, 1.0)).is_none() {
        return;
    }
    let cats = catalog::categories();
    let tabs: Vec<EmojiCell> = cats.iter().map(|_| EmojiCell::default()).collect();
    let tabs = Rc::new(VecModel::from(tabs));
    let cells = Rc::new(VecModel::default());
    ui.set_emoji_tabs(ModelRc::from(tabs.clone()));
    ui.set_emoji_cells(ModelRc::from(cells.clone()));

    let scale = ui.window().scale_factor();
    let state = Rc::new(RefCell::new(State { cats, tab: 0, cells, done: Vec::new(), tabs, scale }));
    state.borrow().draw_tabs();
    WIRED.with(|w| *w.borrow_mut() = Some(state.clone()));
    state.borrow_mut().select(0);

    ui.on_emoji_category({
        let state = state.clone();
        move |i| state.borrow_mut().select(i.max(0) as usize)
    });
    ui.on_emoji_cells_visible(move |first, last| {
        if last >= first {
            state.borrow_mut().render_cells(first.max(0) as usize, last as usize);
        }
    });
}
