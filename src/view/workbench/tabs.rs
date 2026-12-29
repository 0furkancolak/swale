//! The row of tabs above the sheet. It needs only a place to be drawn in.

use gpui_kit::{
    assets::IconName,
    base,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{ContextMenuExt as _, PopupMenuItem},
        tooltip::Tooltip,
    },
    *,
};

use super::{About, AskAssistant, NewQuery, Workbench};
use crate::assets::ASK;

const TAB_HEIGHT: Pixels = px(28.);
const MAX_TAB_WIDTH: Pixels = px(220.);

/// The tab under the pointer while it is moved.
#[derive(Clone)]
struct DraggedTab {
    index: usize,
    title: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let look = h_flex().h(TAB_HEIGHT).px_2p5().text_sm();
        look.bg(theme.secondary).text_color(theme.foreground).child(self.title.clone())
    }
}

/// Tabs, a button for a new query, and Claude at the other end.
pub fn tab_row(workbench: &Entity<Workbench>, cx: &mut App) -> impl IntoElement + use<> {
    workbench.update(cx, |workbench, cx| workbench.render_tab_row(cx))
}

impl Workbench {
    fn render_tab_row(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tabs: Vec<_> = (0..self.tabs.len()).map(|index| self.render_tab(index, cx)).collect();
        let list = base::Tabs::new("tabs")
            .flex()
            .flex_initial()
            .min_w_0()
            .gap_0p5()
            .overflow_x_scroll()
            .track_scroll(&self.scroll)
            .children(tabs);
        let new_query = Button::new("new-query")
            .ghost()
            .small()
            .icon(IconName::Plus)
            .tooltip_with_action(tr!("New query"), &NewQuery, None)
            .on_click(cx.listener(|workbench, _, window, cx| {
                workbench.new_query(&workbench.current_database().to_owned(), window, cx);
            }));
        let ask = Button::new("ask")
            .ghost()
            .small()
            .icon(Icon::empty().path(ASK))
            .label(tr!("Ask"))
            .tooltip_with_action(tr!("Ask AI"), &AskAssistant, None)
            .on_click(cx.listener(|workbench, _, window, cx| workbench.focus_assistant(window, cx)));
        h_flex().size_full().min_w_0().gap_0p5().child(list).child(new_query).child(div().flex_1()).child(ask)
    }

    fn render_tab(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, hovered) = (theme.muted_foreground, theme.list_hover);
        let (selected, text, drop_line) = (theme.secondary, theme.foreground, theme.ring);
        let tab = &self.tabs[index];
        let (id, is_current) = (tab.id, index == self.current);
        let (title, icon) = self.title(tab, cx);
        let whole_name = self.whole_name(tab, cx);

        let close_button = Button::new(("close-tab", id))
            .ghost()
            .xsmall()
            .icon(IconName::X)
            .accessibility_label(tr!("Close %{title}", title))
            .on_click(cx.listener(move |workbench, _, window, cx| {
                cx.stop_propagation();
                if let Some(index) = workbench.tabs.iter().position(|tab| tab.id == id) {
                    workbench.close(index, window, cx);
                }
            }));
        // The first page comes back when nothing else is open, so a cross on it alone would do nothing.
        let is_first_page = matches!(&tab.about, About::Tool(tool)
            if self.first_page.as_ref().is_some_and(|page| page.key == tool.key));
        let can_close = self.tabs.len() > 1 || !is_first_page;

        let dragged = DraggedTab { index, title: title.clone() };
        let head = base::Tab::new(("tab", id))
            .accessibility_label(title.clone())
            .set_position(index + 1, self.tabs.len())
            .selected(is_current)
            .styles(|styles| styles.selected(|style| style.bg(selected).text_color(text)))
            .flex_shrink_0()
            .h(TAB_HEIGHT)
            .max_w(MAX_TAB_WIDTH)
            .pl_2p5()
            .pr_1()
            .gap_2()
            .text_sm()
            .text_color(muted)
            .hover(move |style| if is_current { style } else { style.bg(hovered) })
            .drag_over::<DraggedTab>(move |style, dragged, _, _| {
                // On the side where the tab will stand.
                let style = style.border_color(drop_line);
                if dragged.index < index { style.border_r_2() } else { style.border_l_2() }
            })
            .tooltip(move |window, cx| Tooltip::new(whole_name.clone()).build(window, cx))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .on_drop(cx.listener(move |workbench, dragged: &DraggedTab, _, cx| {
                workbench.move_tab(dragged.index, index, cx);
            }))
            .on_click(cx.listener(move |workbench, _, window, cx| workbench.show(index, window, cx)))
            .on_aux_click(cx.listener(move |workbench, event: &ClickEvent, window, cx| {
                if can_close && event.is_middle_click() {
                    workbench.close(index, window, cx);
                }
            }))
            .child(Icon::new(icon).small())
            // The tab sets the height of a line to that of the letters, which cuts off the "y".
            .child(div().min_w_0().line_height(relative(1.4)).truncate().child(title))
            .children(can_close.then_some(close_button));
        let workbench = cx.entity().downgrade();
        let head = head.context_menu(move |menu, _, _| {
            let one = workbench.clone();
            let close_one = PopupMenuItem::new(tr!("Close")).on_click(move |_, window, cx| {
                _ = one.update(cx, |workbench, cx| workbench.close(index, window, cx));
            });
            let close = |label, is_kept: fn(usize, usize) -> bool| {
                let workbench = workbench.clone();
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    _ = workbench.update(cx, |workbench, cx| {
                        workbench.close_others(|other| is_kept(other, index), window, cx);
                    });
                })
            };
            menu.item(close_one)
                .item(close(tr!("Close others"), |other, clicked| other == clicked))
                .item(close(tr!("Close to the right"), |other, clicked| other <= clicked))
        });
        head.into_any_element()
    }
}
