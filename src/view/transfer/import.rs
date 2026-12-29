//! A CSV or JSON file into a table.

use std::{path::PathBuf, sync::Arc, sync::atomic::Ordering};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex, v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    super::{
        admin::{picker, readable_size},
        format::format_row_count,
        parts::{bar, error_text, message},
    },
    DataArrived, choose_file,
    destination::{Arriving, Destination, Leaving},
    moving::{Input, Moving},
    redraw_while_running, render_progress, sizes,
};
use crate::{
    db::Server,
    runtime,
    transfer::{
        file::{self, Format, Header, Inspection, Progress},
        kind,
    },
};

const DELIMITERS: [(&str, u8); 4] = [
    (phrase!("Comma"), b','),
    (phrase!("Semicolon"), b';'),
    (phrase!("Tab"), b'\t'),
    (phrase!("Pipe"), b'|'),
];

enum State {
    /// With what went wrong with the last file.
    NoFile(Option<String>),
    Inspecting {
        progress: Arc<Progress>,
        size: u64,
        _task: Task<()>,
        _redraw: Task<()>,
    },
    Ready {
        file: Arc<Inspection>,
        destination: Entity<Destination>,
        _changes: Subscription,
    },
}

pub struct ImportView {
    server: Arc<Server>,
    path: PathBuf,
    format: Format,
    state: State,
    moving: Entity<Moving>,
    _moving: [Subscription; 2],
}

impl EventEmitter<DataArrived> for ImportView {}

impl ImportView {
    pub fn new(server: Arc<Server>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let moving = cx.new(Moving::new);
        let arrivals = cx.subscribe(&moving, |_, _, DataArrived, cx| cx.emit(DataArrived));
        let changes = cx.observe(&moving, |_, _, cx| cx.notify());
        Self {
            server,
            path: PathBuf::new(),
            format: Format::Json,
            state: State::NoFile(None),
            moving,
            _moving: [arrivals, changes],
        }
    }

    pub fn open_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.moving.read(cx).is_busy() {
            return;
        }
        self.moving.update(cx, |moving, cx| moving.start_over(cx));
        self.path = path;
        match Format::detect(&self.path) {
            Ok(format) => self.inspect(format, window, cx),
            Err(error) => {
                self.state = State::NoFile(Some(format!("{error:#}")));
                cx.notify();
            }
        }
    }

    /// Reads the whole file, so the types fit every row and not only the first ones.
    fn inspect(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        self.format = format;
        let (path, progress) = (self.path.clone(), Arc::new(Progress::default()));
        let reading = progress.clone();
        let size = path.metadata().map_or(0, |metadata| metadata.len());
        let inspected = runtime::spawn_blocking(cx, move || file::inspect(&path, format, &reading));
        let task = cx.spawn_in(window, async move |view, cx| {
            let inspected = inspected.await;
            _ = view.update_in(cx, |view, window, cx| {
                match inspected {
                    Ok(file) => view.show(file, window, cx),
                    Err(error) => view.state = State::NoFile(Some(format!("{error:#}"))),
                }
                cx.notify();
            });
        });
        let redraw = redraw_while_running(cx);
        self.state = State::Inspecting { progress, size, _task: task, _redraw: redraw };
        cx.notify();
    }

    fn show(&mut self, file: Inspection, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.server.engine();
        let arriving = file.columns.iter().enumerate().map(|(index, column)| {
            let mut values = file.preview.iter().filter_map(|row| row.get(index)?.as_deref());
            Arriving {
                name: column.name.clone(),
                data_type: kind::type_name(engine, column.kind),
                example: values.next().unwrap_or_default().chars().take(80).collect(),
            }
        });
        let arriving = arriving.collect();
        let name = self.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let server = self.server.clone();
        let destination =
            cx.new(|cx| Destination::new(server, &name, arriving, Leaving::Allowed, window, cx));
        let changes = cx.observe(&destination, |_, _, cx| cx.notify());
        self.state = State::Ready { file: Arc::new(file), destination, _changes: changes };
    }

    fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Ready { file, destination, .. } = &self.state else { return };
        let Ok((chosen, target)) = destination.read(cx).target(cx) else { return };
        let input = Input::File(file.clone(), chosen);
        let server = self.server.clone();
        self.moving.update(cx, |moving, cx| moving.propose(&server, target, input, window, cx));
    }

    // Rendering

    fn render_format(&self, cx: &mut Context<Self>) -> Option<Div> {
        let Format::Csv { delimiter, header } = self.format else { return None };
        let known = DELIMITERS.iter().find(|(_, byte)| *byte == delimiter);
        let chosen = known.map_or_else(|| tr!("Other"), |(label, _)| tr!(label));
        let options = DELIMITERS.map(|(label, _)| tr!(label)).to_vec();
        let delimiter_picker = picker("delimiter", chosen, options, cx, move |view, picked, window, cx| {
            if let Some((_, delimiter)) = DELIMITERS.iter().find(|(label, _)| tr!(label) == picked) {
                view.inspect(Format::Csv { delimiter: *delimiter, header }, window, cx);
            }
        });
        let has_header = Checkbox::new("first-line")
            .label(tr!("First line has the names"))
            .checked(header == Header::FirstLine)
            .on_click(cx.listener(move |view, checked: &bool, window, cx| {
                let header = if *checked { Header::FirstLine } else { Header::Missing };
                view.inspect(Format::Csv { delimiter, header }, window, cx);
            }));
        Some(h_flex().gap_3().child(delimiter_picker).child(has_header))
    }

    fn render_file(
        &self,
        file: &Inspection,
        destination: &Entity<Destination>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = destination.read(cx).target(cx);
        let name = self.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let facts = format!(
            "{}, {}",
            format_row_count(file.records as usize, false, None),
            readable_size(file.size())
        );
        let header = bar(cx)
            .child(name)
            .child(div().text_color(cx.theme().muted_foreground).child(facts))
            .children(self.render_format(cx))
            .child(div().flex_1())
            .child(self.render_choose(tr!("Another file"), cx))
            .child(
                Button::new("review-import")
                    .primary()
                    .small()
                    .label(tr!("Review"))
                    .disabled(target.is_err())
                    .on_click(cx.listener(|view, _, window, cx| view.review(window, cx))),
            );
        let error = target.err().map(|error| error_text("target-error", format!("{error:#}"), cx));
        v_flex()
            .size_full()
            .child(header)
            .child(
                v_flex()
                    .id("import-columns")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_3()
                    .child(destination.clone())
                    .children(error),
            )
            .into_any_element()
    }

    fn render_choose(&self, label: String, cx: &mut Context<Self>) -> Button {
        Button::new("choose-file").outline().small().label(label).on_click(cx.listener(|_, _, window, cx| {
            choose_file(window, cx, |view, path, window, cx| view.open_file(path, window, cx))
        }))
    }
}

impl Render for ImportView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if !self.moving.read(cx).is_idle() {
            self.moving.clone().into_any_element()
        } else {
            match &self.state {
                State::NoFile(error) => {
                    message(tr!("Import a file"), tr!("Drop a CSV, JSON or JSON Lines file here."), cx)
                        .children(error.clone().map(|error| error_text("file-error", error, cx)))
                        .child(self.render_choose(tr!("Choose a file"), cx))
                        .into_any_element()
                }
                State::Inspecting { progress, size, .. } => {
                    let read = progress.bytes_read.load(Ordering::Relaxed);
                    let label = tr!("Looking at every row, %{size}", size = sizes(read, *size));
                    let stopping = progress.clone();
                    let stop = Button::new("stop-looking").outline().small().label(tr!("Stop"));
                    let stop = stop.on_click(move |_, _, _| stopping.stop());
                    render_progress(label, read, Some(*size), stop, cx).into_any_element()
                }
                State::Ready { file, destination, .. } => self.render_file(file, destination, cx),
            }
        };
        div()
            .id("import")
            .size_full()
            .when(!self.moving.read(cx).is_busy(), |view| {
                view.on_drop(cx.listener(|view, dropped: &ExternalPaths, window, cx| {
                    if let Some(path) = dropped.paths().first() {
                        view.open_file(path.clone(), window, cx);
                    }
                }))
            })
            .child(content)
    }
}
