//! The dialogs for practice databases: making one, and the questions before one is emptied or removed.

use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        form::{field, v_form},
        h_flex,
        input::{Input, InputState},
        v_flex,
    },
    *,
};

use super::parts::error_text;
use crate::{
    connections::Connection,
    practice::{self, Contents},
    runtime,
};

/// The new database. Its file is there already.
pub struct Created(pub Connection);

pub struct PracticeForm {
    name: Entity<InputState>,
    has_sample_data: bool,
    working: Option<Task<()>>,
    error: Option<String>,
}

impl EventEmitter<Created> for PracticeForm {}

/// Enter makes the database.
pub fn open_form(free_name: String, window: &mut Window, cx: &mut App) -> Entity<PracticeForm> {
    let form = cx.new(|cx| PracticeForm {
        name: cx.new(|cx| InputState::new(window, cx).default_value(free_name)),
        has_sample_data: false,
        working: None,
        error: None,
    });
    let shown_form = form.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let form = shown_form.clone();
        dialog.title(tr!("New practice database")).w(px(440.)).child(shown_form.clone()).on_ok(
            move |_, _, cx| {
                form.update(cx, |form, cx| form.create(cx));
                false
            },
        )
    });
    form.read(cx).name.focus_handle(cx).focus(window, cx);
    form
}

impl PracticeForm {
    fn create(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if self.working.is_some() || name.is_empty() {
            return;
        }
        let contents = if self.has_sample_data { Contents::SampleShop } else { Contents::Nothing };
        let created = runtime::spawn_blocking(cx, move || practice::create(&name, contents));
        self.error = None;
        self.working = Some(cx.spawn(async move |form, cx| {
            let created = created.await;
            _ = form.update(cx, |form, cx| {
                form.working = None;
                match created {
                    Ok(connection) => cx.emit(Created(connection)),
                    Err(error) => form.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for PracticeForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_working = self.working.is_some();
        let hint = tr!("For trying things out. It is a file on this computer.");
        let hint = div().flex_1().min_w_0().text_xs().text_color(cx.theme().muted_foreground).child(hint);
        let name = Input::new(&self.name).id("practice-name").aria_label(tr!("Name"));
        let sample = Checkbox::new("sample-data")
            .label(tr!("With sample data (a small shop)"))
            .checked(self.has_sample_data)
            .on_change(cx.listener(|form, checked, _, cx| {
                form.has_sample_data = *checked;
                cx.notify();
            }));
        let create = Button::new("create-practice")
            .primary()
            .label(tr!("Create"))
            .loading(is_working)
            .disabled(is_working)
            .on_click(cx.listener(|form, _, _, cx| form.create(cx)));
        v_flex()
            .pt_2()
            .gap_4()
            .child(v_form().child(field().label(tr!("Name")).child(name)))
            .child(sample)
            .children(self.error.clone().map(|error| error_text("practice-error", error, cx)))
            .child(h_flex().gap_4().child(hint).child(create))
    }
}

type OnClick = Rc<dyn Fn(&mut Window, &mut App)>;

/// One of the answers to a question about losing something.
#[derive(Clone)]
pub struct Answer {
    id: &'static str,
    label: SharedString,
    loses_data: bool,
    on_click: OnClick,
}

impl Answer {
    pub fn new(
        id: &'static str,
        label: impl Into<SharedString>,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self { id, label: label.into(), loses_data: false, on_click: Rc::new(on_click) }
    }

    pub fn loses_data(self) -> Self {
        Self { loses_data: true, ..self }
    }
}

/// Asks before something is lost. Enter cancels, whatever is on the buttons.
pub fn ask(
    title: String,
    description: impl Into<SharedString>,
    answers: Vec<Answer>,
    window: &mut Window,
    cx: &mut App,
) {
    let description = description.into();
    let cancel_focus = cx.focus_handle();
    let focus = cancel_focus.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let buttons = answers.iter().cloned().map(|answer| {
            let button = Button::new(answer.id).label(answer.label);
            let button = if answer.loses_data { button.danger() } else { button.outline() };
            button.on_click(move |event, window, cx| {
                if !is_enter(event) {
                    window.close_dialog(cx);
                    (answer.on_click)(window, cx);
                }
            })
        });
        let cancel = Button::new("cancel-answer")
            .primary()
            .label(tr!("Cancel"))
            .track_focus(&cancel_focus)
            .on_click(|_, window, cx| window.close_dialog(cx));
        dialog
            .title(title.clone())
            .w(px(480.))
            .child(
                v_flex()
                    .pt_2()
                    .gap_4()
                    .child(div().text_sm().child(description.clone()))
                    .child(h_flex().gap_2().justify_end().children(buttons).child(cancel)),
            )
            .on_ok(|_, _, _| false)
    });
    focus.focus(window, cx);
}

/// The space bar presses a button too, but Enter is pressed too easily.
fn is_enter(event: &ClickEvent) -> bool {
    matches!(event, ClickEvent::Keyboard(KeyboardClickEvent { button: KeyboardButton::Enter, .. }))
}
