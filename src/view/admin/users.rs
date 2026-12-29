//! Users, roles and what they may do.

use std::sync::Arc;

use anyhow::{Result, ensure};
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonGroup, ButtonVariants as _},
        checkbox::Checkbox,
        form::{field, v_form},
        h_flex,
        input::{Input, InputState},
        label::Label,
        resizable::{h_resizable, resizable_panel},
        table::TableState,
        v_flex,
    },
    *,
};

use super::{
    super::{
        grid::{Grid, data_table, new_grid_state, replace_grid},
        parts::{bar, error_text, message},
    },
    Loading, heading, picker, propose, text_field, text_of,
};
use crate::{
    admin::{
        Step, objects, password,
        password::Storage,
        rights::{self, Given, ReadOnlyUser, Role as User, Scope},
    },
    db::{Engine, QueryResult, Server},
    runtime,
};

/// Everything the screen needs to know about the server.
struct Known {
    users: Vec<User>,
    rights: QueryResult,
    storage: Storage,
    databases: Vec<String>,
    database: String,
    schemas: Vec<String>,
    /// Schema and name.
    tables: Vec<(String, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// Can log in and nothing else.
    Plain,
    /// What Swale needs to look at everything and change nothing.
    ReadOnly,
}

enum Detail {
    Nothing,
    New(Purpose),
    User(User),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Covers {
    Database,
    Schema,
    AllTables,
    Table,
}

impl Covers {
    fn all(engine: Engine) -> &'static [Self] {
        match engine {
            Engine::MySql => &[Self::Database, Self::Table],
            _ => &[Self::Database, Self::Schema, Self::AllTables, Self::Table],
        }
    }

    fn label(self) -> String {
        match self {
            Self::Database => tr!("Database"),
            Self::Schema => tr!("Schema"),
            Self::AllTables => tr!("All tables of a schema"),
            Self::Table => tr!("Table"),
        }
    }
}

pub struct UsersView {
    server: Arc<Server>,
    known: Option<Known>,
    loading: Loading,
    detail: Detail,
    name: Entity<InputState>,
    host: Entity<InputState>,
    password: Entity<InputState>,
    shows_password: bool,
    covers: Covers,
    /// The name of the database, schema or table that rights are given on.
    object: String,
    chosen_rights: Vec<&'static str>,
    grid: Entity<TableState<Grid>>,
    /// What everyone may do, which a read-only user could then do too.
    everyone: Vec<String>,
    preparing: Task<()>,
    error: Option<String>,
    _typing: [Subscription; 3],
}

impl UsersView {
    pub fn new(server: Arc<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (name, naming) = text_field("", "swale_reader", window, cx, |_: &mut Self, cx| cx.notify());
        let (host, hosting) =
            text_field("%", tr!("% for anywhere"), window, cx, |_: &mut Self, cx| cx.notify());
        let (password, typing) =
            text_field("", tr!("At least 12 characters"), window, cx, |_: &mut Self, cx| cx.notify());
        password.update(cx, |password, cx| password.set_masked(true, window, cx));
        let grid = cx.new(|cx| new_grid_state(window, cx));
        let mut view = Self {
            server,
            known: None,
            loading: Loading::Done,
            detail: Detail::Nothing,
            name,
            host,
            password,
            shows_password: false,
            covers: Covers::Database,
            object: String::new(),
            chosen_rights: Vec::new(),
            grid,
            everyone: Vec::new(),
            preparing: Task::ready(()),
            error: None,
            _typing: [naming, hosting, typing],
        };
        view.read(cx);
        view
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let server = self.server.clone();
        let read = runtime::spawn(cx, async move { read_everything(&server).await });
        self.loading = Loading::Reading(cx.spawn(async move |view, cx| {
            let read = read.await;
            _ = view.update(cx, |view, cx| {
                view.loading = match read {
                    Ok(known) => {
                        if view.object.is_empty() {
                            view.object = known.database.clone();
                        }
                        view.known = Some(known);
                        Loading::Done
                    }
                    Err(error) => Loading::Failed(format!("{error:#}")),
                };
                view.show_rights(cx);
            });
        }));
        cx.notify();
    }

    fn engine(&self) -> Engine {
        self.server.engine()
    }

    fn open(&mut self, detail: Detail, window: &mut Window, cx: &mut Context<Self>) {
        self.detail = detail;
        self.error = None;
        self.forget_password(window, cx);
        self.show_rights(cx);
    }

    fn forget_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shows_password = false;
        self.password.update(cx, |password, cx| {
            password.set_value("", window, cx);
            password.set_masked(true, window, cx);
        });
    }

    /// The rights of the open user, and those that everyone has.
    fn show_rights(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let (Detail::User(user), Some(known)) = (&self.detail, &self.known) else { return };
        let mysql_name = format!("'{}'@'{}'", user.name, user.host);
        let is_theirs = |row: &&Vec<Option<String>>| {
            let grantee = row.first().and_then(Option::as_deref);
            grantee == Some(&user.name) || grantee == Some("PUBLIC") || grantee == Some(&mysql_name)
        };
        let shown = QueryResult {
            columns: known.rights.columns.clone(),
            rows: known.rights.rows.iter().filter(is_theirs).cloned().collect(),
            is_cut: known.rights.is_cut,
        };
        replace_grid(&self.grid, Grid::of_result(shown, cx), cx);
    }

    fn generate_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match password::generate() {
            Ok(generated) => {
                self.shows_password = true;
                self.password.update(cx, |password, cx| {
                    password.set_value(generated, window, cx);
                    password.set_masked(false, window, cx);
                });
            }
            Err(error) => self.error = Some(format!("{error:#}")),
        }
        cx.notify();
    }

    fn copy_password(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let password = self.password.read(cx).value().to_string();
        cx.write_to_clipboard(ClipboardItem::new_string(password));
    }

    // Changing

    fn change(
        &mut self,
        steps: Result<Vec<Step>>,
        destroyed: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let steps = match steps {
            Ok(steps) => steps,
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                return cx.notify();
            }
        };
        self.error = None;
        let view = cx.weak_entity();
        propose(&self.server, steps, destroyed, window, cx, move |result, _, cx| {
            let has_worked = result.is_ok();
            _ = view.update(cx, |view, cx| {
                if has_worked && matches!(view.detail, Detail::User(_)) {
                    view.chosen_rights.clear();
                }
                view.read(cx);
            });
        });
    }

    fn typed_user(&self, cx: &App) -> User {
        let host = if self.engine() == Engine::MySql { text_of(&self.host, cx) } else { String::new() };
        User::new(&text_of(&self.name, cx), &host)
    }

    fn create(&mut self, purpose: Purpose, window: &mut Window, cx: &mut Context<Self>) {
        let Some(known) = &self.known else { return };
        let (engine, storage, user) = (self.engine(), known.storage, self.typed_user(cx));
        let password = self.password.read(cx).value().to_string();
        if purpose == Purpose::Plain {
            let steps = rights::create_user(engine, &user, storage, &password);
            return self.change(steps, None, window, cx);
        }
        // Whoever creates tables here has to be known first, so that later tables can be read too.
        let (server, schemas, database) =
            (self.server.clone(), known.schemas.clone(), known.database.clone());
        let prepared = runtime::spawn(cx, async move {
            let owners = rights::table_owners(&server, &schemas).await?;
            let everyone = rights::rights_of_everyone(&server, &schemas).await?;
            let wanted = ReadOnlyUser {
                role: &user,
                password: &password,
                database: &database,
                schemas: &schemas,
                owners: &owners,
            };
            Ok((rights::create_read_only_user(engine, storage, &wanted)?, everyone))
        });
        self.preparing = cx.spawn_in(window, async move |view, cx| {
            let prepared = prepared.await;
            _ = view.update_in(cx, |view, window, cx| match prepared {
                Ok((steps, everyone)) => {
                    view.everyone = everyone;
                    view.change(Ok(steps), None, window, cx);
                }
                Err(error) => view.change(Err(error), None, window, cx),
            });
        });
    }

    fn change_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Detail::User(user), Some(known)) = (&self.detail, &self.known) else { return };
        let password = self.password.read(cx).value();
        let steps = rights::change_password(self.engine(), user, known.storage, &password);
        self.change(steps, None, window, cx);
    }

    fn drop_user(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Detail::User(user) = &self.detail else { return };
        let steps = rights::drop_user(self.engine(), user);
        self.change(Ok(steps), Some(user.name.clone()), window, cx);
    }

    fn scope(&self) -> Result<Scope> {
        ensure!(!self.object.is_empty(), said!("Choose what the right is about"));
        let name = self.object.clone();
        Ok(match self.covers {
            Covers::Database => Scope::Database(name),
            Covers::Schema => Scope::Schema(name),
            Covers::AllTables => Scope::AllTables(name),
            Covers::Table => {
                let known = self.known.iter().flat_map(|known| &known.tables);
                let table = known.into_iter().find(|(schema, table)| format!("{schema}.{table}") == name);
                let (schema, name) = table.cloned().unwrap_or_default();
                Scope::Table { schema, name }
            }
        })
    }

    fn change_rights(&mut self, given: Given, window: &mut Window, cx: &mut Context<Self>) {
        let Detail::User(user) = &self.detail else { return };
        let (engine, user) = (self.engine(), user.clone());
        let steps = self
            .scope()
            .and_then(|scope| rights::change_rights(engine, given, &self.chosen_rights, &scope, &user));
        self.change(steps, Some(user.name), window, cx);
    }

    fn cover(&mut self, covers: Covers, cx: &mut Context<Self>) {
        self.covers = covers;
        self.chosen_rights.clear();
        self.object = self.objects().into_iter().next().unwrap_or_default();
        if let (Covers::Database, Some(known)) = (covers, &self.known) {
            self.object = known.database.clone();
        }
        cx.notify();
    }

    /// What can be chosen for the kind of object.
    fn objects(&self) -> Vec<String> {
        let Some(known) = &self.known else { return Vec::new() };
        match self.covers {
            Covers::Database => known.databases.clone(),
            Covers::Schema | Covers::AllTables => known.schemas.clone(),
            Covers::Table => known.tables.iter().map(|(schema, table)| format!("{schema}.{table}")).collect(),
        }
    }

    // Rendering

    fn render_list(&self, users: &[User], cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let new =
            |id: &'static str, label: String, purpose: Purpose| {
                Button::new(id).ghost().small().label(label).on_click(
                    cx.listener(move |view, _, window, cx| view.open(Detail::New(purpose), window, cx)),
                )
            };
        let theme = cx.theme();
        let (selected_color, hovered_color, muted) =
            (theme.list_active, theme.list_hover, theme.muted_foreground);
        let rows = users.iter().enumerate().map(|(index, user)| {
            let is_open = matches!(&self.detail, Detail::User(open) if open == user);
            let kind = match user {
                User { is_administrator: true, .. } => tr!("Administrator"),
                User { can_login: false, .. } => tr!("Role"),
                _ => String::new(),
            };
            let opened = user.clone();
            let row = h_flex()
                .id(index)
                .role(Role::Button)
                .aria_label(user.label())
                .h_7()
                .px_3()
                .gap_2()
                .text_sm()
                .hover(move |row| row.bg(hovered_color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(Label::new(user.label()).id(("user-name", index))),
                )
                .child(div().flex_shrink_0().text_xs().text_color(muted).child(kind))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.open(Detail::User(opened.clone()), window, cx);
                }));
            if is_open { row.bg(selected_color) } else { row }
        });
        let header = bar(cx).child(new("new-user", tr!("New user"), Purpose::Plain)).child(new(
            "new-reader",
            tr!("New read-only user"),
            Purpose::ReadOnly,
        ));
        v_flex()
            .size_full()
            .border_r_1()
            .border_color(theme.border)
            .child(header)
            .child(v_flex().id("users").flex_1().min_h_0().overflow_y_scroll().children(rows))
    }

    fn render_password(&self, cx: &mut Context<Self>) -> Div {
        let has_password = !self.password.read(cx).value().is_empty();
        let password = Input::new(&self.password).id("new-password").aria_label(tr!("Password")).small();
        h_flex()
            .gap_2()
            .child(if self.shows_password { password } else { password.mask_toggle() })
            .child(
                Button::new("generate")
                    .outline()
                    .small()
                    .label(tr!("Generate"))
                    .on_click(cx.listener(|view, _, window, cx| view.generate_password(window, cx))),
            )
            .child(
                Button::new("copy-password")
                    .outline()
                    .small()
                    .label(tr!("Copy"))
                    .disabled(!has_password)
                    .on_click(cx.listener(|view, _, window, cx| view.copy_password(window, cx))),
            )
    }

    fn render_new(&self, purpose: Purpose, cx: &mut Context<Self>) -> AnyElement {
        let database = self.known.as_ref().map(|known| known.database.clone()).unwrap_or_default();
        let note = match purpose {
            Purpose::Plain => tr!("Can log in and do nothing else until you grant it rights."),
            Purpose::ReadOnly => {
                tr!(
                    "Reads every table of %{database}, later ones included, and the server refuses its writes.",
                    database
                )
            }
        };
        let host = (self.engine() == Engine::MySql).then(|| {
            field()
                .label(tr!("Connects from"))
                .child(Input::new(&self.host).id("user-host").aria_label(tr!("Host")).small())
        });
        let form = v_form()
            .child(
                field()
                    .label(tr!("Name"))
                    .child(Input::new(&self.name).id("user-name").aria_label(tr!("Name")).small()),
            )
            .children(host)
            .child(field().label(tr!("Password")).child(self.render_password(cx)));
        let everyone = self
            .everyone
            .iter()
            .map(|sentence| div().text_sm().text_color(cx.theme().warning).child(sentence.clone()));
        let review = Button::new("create-user")
            .primary()
            .small()
            .label(tr!("Review"))
            .on_click(cx.listener(move |view, _, window, cx| view.create(purpose, window, cx)));
        v_flex()
            .p_3()
            .gap_3()
            .max_w(px(480.))
            .child(div().text_sm().text_color(cx.theme().muted_foreground).child(note))
            .child(form)
            .children(everyone)
            .children(self.render_error(cx))
            .child(h_flex().child(review))
            .into_any_element()
    }

    fn render_error(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        Some(error_text("user-error", self.error.clone()?, cx))
    }

    fn render_user(&self, user: &User, cx: &mut Context<Self>) -> AnyElement {
        let member_of = if user.member_of.is_empty() {
            String::new()
        } else {
            tr!("Member of %{roles}", roles = user.member_of)
        };
        let header = bar(cx)
            .child(user.label())
            .child(div().text_color(cx.theme().muted_foreground).child(member_of))
            .child(div().flex_1())
            .child(
                Button::new("drop-user")
                    .ghost()
                    .small()
                    .label(tr!("Drop"))
                    .on_click(cx.listener(|view, _, window, cx| view.drop_user(window, cx))),
            );
        let has_password = !self.password.read(cx).value().is_empty();
        let password = v_flex().gap_1().child(heading(tr!("New password"), cx)).child(
            self.render_password(cx).child(
                Button::new("change-password")
                    .outline()
                    .small()
                    .label(tr!("Review"))
                    .disabled(!has_password)
                    .on_click(cx.listener(|view, _, window, cx| view.change_password(window, cx))),
            ),
        );
        let rights = div()
            .flex_1()
            .min_h_0()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(data_table(&self.grid, cx));
        v_flex()
            .size_full()
            .child(header)
            .child(
                v_flex()
                    .flex_shrink_0()
                    .p_3()
                    .gap_4()
                    .child(password)
                    .child(self.render_grant(cx))
                    .children(self.render_error(cx)),
            )
            .child(rights)
            .into_any_element()
    }

    fn render_grant(&self, cx: &mut Context<Self>) -> Div {
        let engine = self.engine();
        let kinds = Covers::all(engine).iter().map(|covers| {
            Button::new(covers.label())
                .label(covers.label())
                .selected(self.covers == *covers)
                .on_click(cx.listener(move |view, _, _, cx| view.cover(*covers, cx)))
        });
        let object =
            picker("right-object", self.object.clone(), self.objects(), cx, |view, picked, _, cx| {
                view.object = picked;
                cx.notify();
            });
        let known_rights = self.scope().map(|scope| scope.rights(engine)).unwrap_or_default();
        let choices = known_rights.iter().map(|right| {
            Checkbox::new(*right).label(*right).checked(self.chosen_rights.contains(right)).on_click(
                cx.listener(move |view, checked: &bool, _, cx| {
                    view.chosen_rights.retain(|chosen| chosen != right);
                    if *checked {
                        view.chosen_rights.push(right);
                    }
                    cx.notify();
                }),
            )
        });
        let change = |id: &'static str, label: String, given: Given| {
            Button::new(id)
                .outline()
                .small()
                .label(label)
                .disabled(self.chosen_rights.is_empty())
                .on_click(cx.listener(move |view, _, window, cx| view.change_rights(given, window, cx)))
        };
        v_flex()
            .gap_2()
            .child(heading(tr!("Rights"), cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(ButtonGroup::new("right-kinds").outline().small().children(kinds))
                    .child(object),
            )
            .child(h_flex().flex_wrap().gap_x_4().gap_y_2().children(choices))
            .child(h_flex().gap_2().child(change("grant", tr!("Grant"), Given::Grant)).child(change(
                "revoke",
                tr!("Revoke"),
                Given::Revoke,
            )))
    }
}

impl Render for UsersView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(known) = &self.known else {
            return self.loading.render(cx).unwrap_or_else(|| div().into_any_element());
        };
        let detail = match &self.detail {
            Detail::Nothing => {
                message(tr!("Nobody is open"), tr!("Choose a user to see and change what they may do."), cx)
                    .into_any_element()
            }
            Detail::New(purpose) => self.render_new(*purpose, cx),
            Detail::User(user) => self.render_user(user, cx),
        };
        h_resizable("users-split")
            .child(
                resizable_panel()
                    .size(px(300.))
                    .size_range(px(240.)..px(520.))
                    .child(self.render_list(&known.users, cx)),
            )
            .child(resizable_panel().child(detail))
            .into_any_element()
    }
}

async fn read_everything(server: &Server) -> Result<Known> {
    let listed = objects::list(server).await?;
    let is_kind = |kind| listed.iter().filter(move |object| object.kind == kind);
    let schemas = is_kind(objects::Kind::Schema).map(|object| object.name.clone()).collect();
    let tables = is_kind(objects::Kind::Table).map(|object| (object.schema.clone(), object.name.clone()));
    Ok(Known {
        users: rights::roles(server).await?,
        rights: rights::rights(server).await?,
        storage: rights::password_storage(server).await?,
        databases: server.databases().await?,
        database: server.current_database().await?,
        schemas,
        tables: tables.collect(),
    })
}
