//! A list to choose from with a search field on top: earlier queries and saved ones.

use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, WindowExt as _,
        command::{Command, CommandItem, CommandState},
        h_flex, v_flex,
    },
    *,
};

/// More are neither read nor worth drawing. The search reaches the rest.
const MAX_SHOWN: usize = 200;

pub struct Pick {
    pub title: SharedString,
    pub detail: SharedString,
    pub is_failed: bool,
    pub button: Option<Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>>,
}

type Search<T> = Box<dyn Fn(&T, &str) -> bool>;
type Describe<T> = Box<dyn Fn(&T) -> Pick>;
type OnChoose<T> = Rc<dyn Fn(&T, &mut Window, &mut App)>;
type Footer = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

pub struct PickList<T> {
    pub items: Vec<Rc<T>>,
    pub placeholder: String,
    pub nothing: String,
    pub search: Search<T>,
    pub describe: Describe<T>,
    pub on_choose: OnChoose<T>,
    pub footer: Option<Footer>,
    state: Entity<CommandState>,
}

impl<T: 'static> PickList<T> {
    pub fn new(
        items: Vec<T>,
        search: impl Fn(&T, &str) -> bool + 'static,
        describe: impl Fn(&T) -> Pick + 'static,
        on_choose: impl Fn(&T, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        Self {
            items: items.into_iter().map(Rc::new).collect(),
            placeholder: tr!("Search"),
            nothing: tr!("Nothing found"),
            search: Box::new(search),
            describe: Box::new(describe),
            on_choose: Rc::new(on_choose),
            footer: None,
            state: cx.new(|cx| CommandState::new(window, cx)),
        }
    }

    /// It closes when something is chosen, and with Escape.
    pub fn open(self, window: &mut Window, cx: &mut App) -> Entity<Self> {
        let list = cx.new(|_| self);
        let shown = list.clone();
        let needs_focus = std::cell::Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if needs_focus.replace(false) {
                shown.read(cx).state.clone().update(cx, |state, cx| state.focus(window, cx));
            }
            dialog.w(px(680.)).p_0().close_button(false).child(shown.clone())
        });
        list
    }
}

impl<T: 'static> Render for PickList<T> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = self.state.read(cx).query(cx);
        let found: Vec<Rc<T>> =
            self.items.iter().filter(|item| (self.search)(item, &text)).take(MAX_SHOWN).cloned().collect();
        let rows: Vec<CommandItem> = found.iter().map(|item| row((self.describe)(item))).collect();
        let on_choose = self.on_choose.clone();
        let nothing = if self.items.is_empty() { self.nothing.clone() } else { tr!("Nothing found") };
        let command = Command::new(&self.state)
            .bordered(false)
            .placeholder(self.placeholder.clone())
            .filterable(false)
            .items(rows)
            .max_h(px(420.))
            .empty(move |_, _, cx| {
                div().p_4().text_sm().text_color(cx.theme().muted_foreground).child(nothing.clone())
            })
            .on_query(cx.listener(|_, _: &str, _, cx| cx.notify()))
            .on_confirm(move |chosen, window, cx| {
                let Some(item) = found.get(chosen.row).cloned() else { return };
                window.close_dialog(cx);
                on_choose(&item, window, cx);
            });
        match self.footer.clone().filter(|_| !self.items.is_empty()) {
            Some(footer) => command.footer(move |_, window, cx| footer(window, cx)),
            None => command,
        }
    }
}

fn row(pick: Pick) -> CommandItem {
    let label = pick.title.clone();
    CommandItem::new().label(label).child(move |window, cx| {
        let theme = cx.theme();
        let detail_color = if pick.is_failed { theme.danger } else { theme.muted_foreground };
        let texts = v_flex()
            .flex_1()
            .min_w_0()
            .gap_0p5()
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .child(pick.title.clone()),
            )
            .child(div().truncate().text_xs().text_color(detail_color).child(pick.detail.clone()));
        let button = pick.button.as_ref().map(|button| button(window, cx));
        h_flex().w_full().min_w_0().py_0p5().gap_2().child(texts).children(button)
    })
}
