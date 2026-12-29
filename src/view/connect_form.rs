//! The dialog that adds or edits a connection. One pasted URL is enough. The separate fields show the same
//! connection, so a change on either side shows on the other. A database file may be dropped on the form.

use std::{path::Path, time::Instant};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        form::{Field, field, v_form},
        h_flex,
        input::{Input, InputEvent, InputState},
        label::Label,
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    approval::how_changes_run,
    local_databases::{Chosen, LocalDatabases},
    parts::error_text,
};
use crate::{
    certificates,
    connection_url::{self, ConnectionUrl, PastedUrl},
    connections::{Connection, Environment},
    db::{Engine, details},
    discovery::{self, Found},
    platform::SECRET_STORE,
    products::{PRODUCTS, Product},
    runtime,
    secrets::{self, Credentials, NeedsEncryption, Secret},
    session_settings, ssh,
};

/// The connection to keep. Its password is already in the keychain.
pub struct Submitted {
    pub connection: Connection,
    pub opens_it: bool,
}

pub struct ConnectForm {
    /// None while adding a new one.
    edited: Option<Connection>,
    /// What the fields say, except for a port that is not a number.
    url: ConnectionUrl,
    url_text: Entity<InputState>,
    /// What the URL field held before its last change.
    last_url_text: SharedString,
    shows_details: bool,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    database: Entity<InputState>,
    file: Entity<InputState>,
    ssh_server: Entity<InputState>,
    /// The names in the ssh config of the person.
    ssh_hosts: Vec<String>,
    session_settings: Entity<InputState>,
    /// In the order of `certificates::options`. An engine can have fewer.
    certificates: [Entity<InputState>; 3],
    /// What few people need.
    shows_more: bool,
    parameters: Vec<Parameter>,
    /// The options of the pasted URL that belong in the keychain. They have no row.
    secret_options: Vec<(String, Secret)>,
    /// What runs on this Mac. None while editing.
    local_databases: Option<(Entity<LocalDatabases>, Subscription)>,
    /// The database is somewhere else, although the address says this Mac.
    is_behind_tunnel: bool,
    /// Everything else is filled in.
    lacks_only_password: bool,
    /// What the person pressed. None follows the name and the host.
    environment: Option<Environment>,
    allows_plain_password: bool,
    /// The password was not sent, because it would have travelled in the open.
    offers_plain_password: bool,
    working: Option<(Purpose, Task<()>)>,
    /// What the last test found out.
    tested: Option<String>,
    error: Option<String>,
    _changes: Vec<Subscription>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Test,
    Save,
    Connect,
}

/// A row with one more option of the URL.
struct Parameter {
    name: Entity<InputState>,
    value: Entity<InputState>,
    _changes: [Subscription; 2],
}

impl EventEmitter<Submitted> for ConnectForm {}

impl ConnectForm {
    pub fn new(edited: Option<Connection>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut input =
            |placeholder: String| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let url_text = input(tr!("Paste a URL, such as postgres://me@localhost/shop"));
        let name = input(String::new());
        let host = input("localhost".to_owned());
        let port = input(String::new());
        let user = input(String::new());
        let database = input(tr!("Optional"));
        let file = input(tr!("Choose a file, or drop it here"));
        let ssh_server = input(tr!("Optional, such as me@bastion.example"));
        let session_settings = input(tr!("Optional, such as SET search_path = shop"));
        let certificates = [(); 3].map(|()| input(tr!("Optional, a file")));
        let password_hint = if edited.is_some() { tr!("Unchanged") } else { String::new() };
        let password = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(password_hint));
        let mut changes = vec![cx.subscribe_in(&url_text, window, Self::on_url_event)];
        changes.extend(
            [&host, &port, &user, &database, &file, &ssh_server, &session_settings]
                .into_iter()
                .chain(&certificates)
                .map(|field| cx.subscribe_in(field, window, Self::on_detail_event)),
        );
        let mut form = Self {
            shows_details: edited.is_some(),
            edited,
            url: ConnectionUrl::new(&PRODUCTS[0]),
            url_text,
            last_url_text: SharedString::default(),
            name,
            host,
            port,
            user,
            password,
            database,
            file,
            ssh_server,
            ssh_hosts: ssh::known_hosts_of_config(),
            session_settings,
            certificates,
            shows_more: false,
            parameters: Vec::new(),
            secret_options: Vec::new(),
            local_databases: None,
            is_behind_tunnel: false,
            lacks_only_password: false,
            environment: None,
            allows_plain_password: false,
            offers_plain_password: false,
            working: None,
            tested: None,
            error: None,
            _changes: changes,
        };
        if let Some(connection) = form.edited.clone() {
            set_text(&form.name, &connection.name, window, cx);
            set_text(&form.ssh_server, &connection.ssh_server, window, cx);
            set_text(&form.session_settings, &connection.session_settings, window, cx);
            form.shows_more = !connection.ssh_server.is_empty() || !connection.session_settings.is_empty();
            if let Some(pasted) = connection_url::parse(&connection.url) {
                form.fill(pasted, window, cx);
                form.show_url(window, cx);
            }
        }
        form.show_placeholders(window, cx);
        form
    }

    /// Shows what runs on this Mac above the fields. The saved ones among it open on a click.
    pub fn offer_local_databases(
        &mut self,
        saved: Vec<Connection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = cx.new(|cx| LocalDatabases::new(saved, cx));
        let chosen = cx.subscribe_in(&list, window, |form, _, chosen, window, cx| match chosen {
            Chosen::Saved(connection) | Chosen::LoggedIn(connection) => {
                cx.emit(Submitted { connection: connection.clone(), opens_it: true });
            }
            Chosen::Unopened { found, reason } => form.fill_found(found, reason.clone(), window, cx),
        });
        self.local_databases = Some((list, chosen));
    }

    /// Only the password is left to type. The reason says why logging in did not work without it.
    pub fn fill_found(
        &mut self,
        found: &Found,
        reason: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // They belong to the server that was here before.
        set_text(&self.password, "", window, cx);
        set_text(&self.ssh_server, "", window, cx);
        self.secret_options.clear();
        self.environment = None;
        self.fill(PastedUrl { url: found.url(), password: None, secret_options: Vec::new() }, window, cx);
        self.is_behind_tunnel = found.is_tunnel;
        self.lacks_only_password = true;
        set_text(&self.name, &found.name, window, cx);
        self.show_url(window, cx);
        self.shows_details = true;
        self.error = reason;
        self.first_field(cx).focus(window, cx);
    }

    pub fn first_field(&self, cx: &App) -> FocusHandle {
        let field = match self.shows_details {
            false => &self.url_text,
            true if self.lacks_only_password => &self.password,
            true if self.url.product.engine().is_file() => &self.file,
            true => &self.host,
        };
        field.focus_handle(cx)
    }

    // The URL and the details follow each other

    fn on_url_event(
        &mut self,
        field: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = field.read(cx).value();
        match event {
            // The URL that this form wrote itself says less than the pasted one.
            InputEvent::Change if text == self.last_url_text => {}
            InputEvent::Change => {
                let is_pasted = text.len() > self.last_url_text.len() + 1;
                self.last_url_text = text.clone();
                self.error = connection_url::unknown_scheme(&text);
                if let Some(pasted) = connection_url::parse(&text) {
                    if is_pasted && !self.url.host.is_empty() && self.url.host != pasted.url.host {
                        // They belong to the server that was here before.
                        set_text(&self.password, "", window, cx);
                        self.secret_options.clear();
                    }
                    self.fill(pasted, window, cx);
                    // Someone who types would lose the cursor.
                    if is_pasted {
                        self.show_url(window, cx);
                    }
                } else if Path::new(text.trim()).is_absolute() && Path::new(text.trim()).is_file() {
                    self.fill_file(Path::new(text.trim()), window, cx);
                }
                cx.notify();
            }
            // Takes a typed password out of sight.
            InputEvent::Blur if connection_url::parse(&text).is_some() => self.show_url(window, cx),
            _ => {}
        }
    }

    fn on_detail_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let InputEvent::Change = event {
            self.read_details(window, cx);
        }
    }

    fn read_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
        self.url.host = text(&self.host);
        self.url.port = text(&self.port).parse().ok();
        self.url.user = text(&self.user);
        self.url.database =
            text(if self.url.product.engine().is_file() { &self.file } else { &self.database });
        // The URL field is readable, so a secret parameter only shows in its own row.
        let names =
            certificates::options(self.url.product.engine()).iter().map(|option| option.name.to_owned());
        let files = names.zip(self.certificates.iter().map(text)).filter(|(_, path)| !path.is_empty());
        let parameters =
            self.typed_parameters(cx).filter(|(name, value)| !connection_url::is_secret(name, value));
        self.url.other_options = files.chain(parameters).collect();
        self.show_url(window, cx);
    }

    fn typed_parameters(&self, cx: &App) -> impl Iterator<Item = (String, String)> {
        let text = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
        let parameters = self.parameters.iter();
        parameters
            .map(move |parameter| (text(&parameter.name), text(&parameter.value)))
            .filter(|(name, _)| !name.is_empty())
    }

    fn all_secret_options(&self, cx: &App) -> Vec<(String, Secret)> {
        let typed = self.typed_parameters(cx).filter(|(name, value)| connection_url::is_secret(name, value));
        let typed = typed.map(|(name, value)| (name, Secret::new(value)));
        self.secret_options.iter().cloned().chain(typed).collect()
    }

    /// Writes the connection into the URL field, without its password.
    fn show_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tested = None;
        // Half a connection has no URL yet, and the button says what is missing.
        let url = self.url.to_url().unwrap_or_default();
        set_text(&self.url_text, &url, window, cx);
        self.last_url_text = url.into();
        self.show_placeholders(window, cx);
        cx.notify();
    }

    fn fill(&mut self, pasted: PastedUrl, window: &mut Window, cx: &mut Context<Self>) {
        let url = pasted.url;
        set_text(&self.host, &url.host, window, cx);
        set_text(&self.port, &url.port.map(|port| port.to_string()).unwrap_or_default(), window, cx);
        set_text(&self.user, &url.user, window, cx);
        let field = if url.product.engine().is_file() { &self.file } else { &self.database };
        set_text(field, &url.database, window, cx);
        if let Some(password) = pasted.password {
            set_text(&self.password, &password, window, cx);
        }
        self.parameters.clear();
        for field in &self.certificates {
            set_text(field, "", window, cx);
        }
        for (name, value) in &url.other_options {
            let mut files = certificates::options(url.product.engine()).iter();
            match files.position(|option| option.name.eq_ignore_ascii_case(name)) {
                Some(index) => set_text(&self.certificates[index], value, window, cx),
                None => self.add_parameter(name, value, window, cx),
            }
        }
        self.shows_more |= !url.other_options.is_empty() || url.finds_servers_in_dns;
        if !pasted.secret_options.is_empty() {
            self.secret_options = pasted.secret_options;
        }
        self.url = url;
        self.is_behind_tunnel = false;
        self.lacks_only_password = false;
        self.show_placeholders(window, cx);
    }

    fn fill_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        match ConnectionUrl::of_file(path) {
            Some(url) => {
                self.error = None;
                self.fill(PastedUrl { url, password: None, secret_options: Vec::new() }, window, cx);
                self.show_url(window, cx);
            }
            None => self.error = Some(tr!("The path of this file is not readable text")),
        }
        cx.notify();
    }

    fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = PathPromptOptions { files: true, directories: false, multiple: false, prompt: None };
        let chosen = cx.prompt_for_paths(options);
        cx.spawn_in(window, async move |form, cx| {
            if let Ok(Ok(Some(paths))) = chosen.await
                && let Some(path) = paths.first()
            {
                _ = form.update_in(cx, |form, window, cx| form.fill_file(path, window, cx));
            }
        })
        .detach();
    }

    /// Makes an empty file, which SQLite takes for an empty database.
    fn create_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let home = std::env::home_dir().unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&home.join("Documents"), Some(&tr!("New database.db")));
        cx.spawn_in(window, async move |form, cx| {
            let Ok(Ok(Some(path))) = chosen.await else { return };
            _ = form.update_in(cx, |form, window, cx| {
                // Never empties a file that is there, whatever the person told macOS.
                match std::fs::File::create_new(&path) {
                    Ok(_) => form.fill_file(&path, window, cx),
                    Err(error) => {
                        form.error =
                            Some(tr!("%{path} could not be made: %{error}", path = path.display(), error))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_placeholders(&self, window: &mut Window, cx: &mut Context<Self>) {
        let port = self.url.product.default_port().to_string();
        self.port.update(cx, |field, cx| field.set_placeholder(port, window, cx));
        let suggested_name = Some(self.url.suggested_name()).filter(|name| !name.is_empty());
        let name = suggested_name.unwrap_or_else(|| tr!("Optional"));
        self.name.update(cx, |field, cx| field.set_placeholder(name, window, cx));
    }

    fn choose_product(&mut self, product: &'static Product, window: &mut Window, cx: &mut Context<Self>) {
        if self.url.product.engine() != product.engine() {
            // Each engine wants other files.
            for field in &self.certificates {
                set_text(field, "", window, cx);
            }
        }
        self.url.product = product;
        self.url.finds_servers_in_dns &= product.engine() == Engine::MongoDb;
        self.read_details(window, cx);
    }

    fn add_parameter(&mut self, name: &str, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut input = |placeholder: String, text: &str| {
            let text = text.to_owned();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(text))
        };
        let (name, value) = (input(tr!("Name"), name), input(tr!("Value"), value));
        let changes = [&name, &value].map(|field| cx.subscribe_in(field, window, Self::on_detail_event));
        self.parameters.push(Parameter { name, value, _changes: changes });
        cx.notify();
    }

    // Submitting

    /// What to save, and apart from it what is secret.
    fn connection(&self, cx: &App) -> anyhow::Result<(Connection, Credentials)> {
        let port = self.port.read(cx).value().trim().to_owned();
        if !port.is_empty() && self.url.port.is_none() {
            anyhow::bail!(said!("%{port} is not a valid port", port = port));
        }
        let typed_name = self.name.read(cx).value().trim().to_owned();
        let name = if typed_name.is_empty() { self.url.suggested_name() } else { typed_name };
        let password = Some(self.password.read(cx).value()).filter(|password| !password.is_empty());
        let credentials = Credentials {
            password: password.map(|password| Secret::new(password.to_string())),
            options: self.all_secret_options(cx),
        };
        let url = self.url.to_url()?;
        let is_file = self.url.product.engine().is_file();
        let ssh_server = if is_file { "".into() } else { self.ssh_server.read(cx).value() };
        let ssh_server = ssh_server.trim().to_owned();
        let mut connection = match &self.edited {
            Some(edited) => edited.with_details(name, url, ssh_server),
            None => Connection::new(name, url).through(ssh_server),
        };
        if self.is_behind_tunnel {
            connection.environment = discovery::environment_behind_tunnel(&connection.name, &connection.url);
        }
        if let Some(environment) = self.environment {
            connection.environment = Some(environment);
        }
        connection.allows_plain_password |= self.allows_plain_password;
        let has_settings = session_settings::has_settings(self.url.product.engine());
        let settings = if has_settings { self.session_settings.read(cx).value() } else { "".into() };
        connection.session_settings = settings.trim().to_owned();
        connection.parse_session_settings()?;
        Ok((connection, credentials))
    }

    /// Tries the connection first, so what opens is known to work.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.submit(Purpose::Connect, cx);
    }

    /// Says whether the details work, and keeps nothing.
    fn test(&mut self, cx: &mut Context<Self>) {
        self.submit(Purpose::Test, cx);
    }

    /// Keeps the details without trying them, for a server that is out of reach right now.
    fn save(&mut self, cx: &mut Context<Self>) {
        self.submit(Purpose::Save, cx);
    }

    fn submit(&mut self, purpose: Purpose, cx: &mut Context<Self>) {
        if self.working.is_some() {
            return;
        }
        self.error = None;
        self.tested = None;
        match self.connection(cx) {
            Err(error) => self.error = Some(format!("{error:#}")),
            // Closing the dialog drops this task, so a password is only kept for a connection that gets saved.
            Ok((connection, typed)) => {
                let task = cx.spawn(async move |form, cx| {
                    let submitted = try_and_keep_password(connection, typed, purpose, cx).await;
                    _ = form.update(cx, |form, cx| {
                        form.working = None;
                        match submitted {
                            Ok(Tried::Tested(answer)) => form.tested = Some(answer),
                            Ok(Tried::Kept(connection)) => {
                                cx.emit(Submitted { connection, opens_it: purpose == Purpose::Connect });
                            }
                            Err(error) => {
                                form.offers_plain_password |= error.is::<NeedsEncryption>();
                                form.error = Some(format!("{error:#}"));
                            }
                        }
                        cx.notify();
                    });
                });
                self.working = Some((purpose, task));
            }
        }
        cx.notify();
    }
}

enum Tried {
    /// Such as "PostgreSQL 17.6 answered in 84 ms".
    Tested(String),
    Kept(Connection),
}

/// Without a new password the saved one stays, if it was saved for the same server.
async fn try_and_keep_password(
    connection: Connection,
    typed: Credentials,
    purpose: Purpose,
    cx: &mut AsyncApp,
) -> anyhow::Result<Tried> {
    let credentials = if typed.password.is_some() && !typed.options.is_empty() {
        typed
    } else {
        let saved_for = connection.clone();
        let saved = cx.update(|cx| runtime::spawn_blocking(cx, move || secrets::load(&saved_for))).await;
        let saved = match saved {
            // It belongs to another server, or the keychain did not give it. The typed one takes its place.
            Err(_) if typed.password.is_some() => Credentials::default(),
            saved => saved?,
        };
        let options = if typed.options.is_empty() { saved.options } else { typed.options };
        Credentials { password: typed.password.or(saved.password), options }
    };
    if purpose != Purpose::Save {
        let (connection, credentials) = (connection.clone(), credentials.clone());
        let trying = async move {
            let started = Instant::now();
            let server = connection.open_with("", &credentials).await?;
            let time = started.elapsed();
            if purpose == Purpose::Connect {
                return Ok(None);
            }
            // Some logins may connect and not ask this.
            let version = details::read_facts(&server).await.ok().and_then(|facts| facts.version);
            let product = connection_url::parse(&connection.url).map(|parsed| parsed.url.product.label());
            let name: Vec<&str> = product.into_iter().chain(version.as_deref()).collect();
            anyhow::Ok(Some(tr!(
                "%{server} answered in %{milliseconds} ms",
                server = name.join(" "),
                milliseconds = time.as_millis()
            )))
        };
        let tested = cx.update(|cx| runtime::spawn(cx, trying)).await?;
        if let Some(answer) = tested {
            return Ok(Tried::Tested(answer));
        }
    }
    let saved_for = connection.clone();
    cx.update(|cx| runtime::spawn_blocking(cx, move || secrets::save(&saved_for, &credentials))).await?;
    Ok(Tried::Kept(connection))
}

fn set_text(field: &Entity<InputState>, text: &str, window: &mut Window, cx: &mut App) {
    let text = text.to_owned();
    field.update(cx, |field, cx| field.set_value(text, window, cx));
}

/// Its logo, which takes the colour of the text around it.
pub fn product_icon(product: &Product) -> Icon {
    match product.logo() {
        Some(path) => Icon::empty().path(path),
        None => Icon::new(IconName::Database),
    }
}

impl ConnectForm {
    fn render_product_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let form = cx.entity().downgrade();
        let chosen = self.url.product;
        let button = Button::new("product").outline().icon(product_icon(chosen)).label(chosen.label());
        button.dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            let menu = menu.min_w(px(200.)).max_h(px(360.)).scrollable(true);
            PRODUCTS.iter().fold(menu, |menu, product| {
                let form = form.clone();
                let item = PopupMenuItem::new(product.label()).icon(product_icon(product));
                menu.item(item.on_click(move |_, window, cx| {
                    _ = form.update(cx, |form, cx| form.choose_product(product, window, cx));
                }))
            })
        })
    }

    fn render_file_field(&self, cx: &mut Context<Self>) -> Div {
        let choose = Button::new("choose-file")
            .outline()
            .label(tr!("Choose…"))
            .on_click(cx.listener(|form, _, window, cx| form.choose_file(window, cx)));
        let create = Button::new("create-file")
            .outline()
            .label(tr!("New…"))
            .on_click(cx.listener(|form, _, window, cx| form.create_file(window, cx)));
        let file = Input::new(&self.file).id("file").aria_label(tr!("File"));
        let file = h_flex().gap_2().child(div().flex_1().child(file)).child(choose).child(create);
        v_flex().child(v_form().child(field().label(tr!("File")).child(file)))
    }

    fn render_server_fields(&self, cx: &mut Context<Self>) -> Div {
        let engine = self.url.product.engine();
        let (user_label, password_label) = match engine {
            Engine::Qdrant => (tr!("User"), tr!("API key")),
            Engine::Elasticsearch => (tr!("User"), tr!("Password, or API key without a user")),
            _ => (tr!("User"), tr!("Password")),
        };
        let pair =
            |one, other: Div| h_flex().items_start().gap_3().child(div().flex_1().child(one)).child(other);
        let host = v_form().child(text_field("host", tr!("Host"), &self.host));
        let port = div().w(px(110.)).child(v_form().child(text_field("port", tr!("Port"), &self.port)));
        let user = v_form().child(text_field("user", user_label, &self.user));
        let password = v_form().child(text_field("password", password_label, &self.password));
        let tls = Checkbox::new("tls")
            .label(tr!("Require TLS and verify the certificate"))
            .checked(self.url.requires_tls)
            .on_change(cx.listener(|form, checked, window, cx| {
                form.url.requires_tls = *checked;
                form.show_url(window, cx);
            }));
        let dns = Checkbox::new("dns")
            .label(tr!("Look up the servers in DNS (mongodb+srv)"))
            .checked(self.url.finds_servers_in_dns)
            .on_change(cx.listener(|form, checked, window, cx| {
                form.url.finds_servers_in_dns = *checked;
                form.show_url(window, cx);
            }));
        v_flex()
            .gap_4()
            .child(pair(host, port))
            .child(pair(user, div().flex_1().child(password)))
            .child(v_form().child(text_field("database", tr!("Database"), &self.database)))
            .child(tls)
            .child(h_flex().child(self.render_more_button(cx)))
            .when(self.shows_more, |this| {
                this.child(self.render_ssh_server(cx))
                    .children((engine == Engine::MongoDb).then_some(dns))
                    .children(self.render_certificates(cx))
                    .children(session_settings::has_settings(engine).then(|| {
                        v_form().child(text_field(
                            "session-settings",
                            tr!("Settings after connecting"),
                            &self.session_settings,
                        ))
                    }))
                    .child(self.render_parameters(cx))
            })
    }

    fn render_more_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let icon = if self.shows_more { IconName::ChevronDown } else { IconName::ChevronRight };
        left_aligned(Button::new("more").icon(icon).label(tr!("More"))).on_click(cx.listener(
            |form, _, _, cx| {
                form.shows_more = !form.shows_more;
                cx.notify();
            },
        ))
    }

    fn render_ssh_server(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let form = cx.entity().downgrade();
        let hosts = self.ssh_hosts.clone();
        let choose = (!hosts.is_empty()).then(|| {
            Button::new("ssh-hosts").outline().label(tr!("Choose")).dropdown_caret(true).dropdown_menu(
                move |menu, _, _| {
                    let menu = menu.min_w(px(200.)).max_h(px(300.)).scrollable(true);
                    hosts.iter().fold(menu, |menu, host| {
                        let (form, chosen) = (form.clone(), host.clone());
                        menu.item(PopupMenuItem::new(host.clone()).on_click(move |_, window, cx| {
                            _ = form.update(cx, |form, cx| set_text(&form.ssh_server, &chosen, window, cx));
                        }))
                    })
                },
            )
        });
        let input = Input::new(&self.ssh_server).id("ssh-server").aria_label(tr!("SSH server"));
        let input = h_flex().gap_2().child(div().flex_1().child(input)).children(choose);
        v_form().child(field().label(tr!("SSH server")).child(input))
    }

    fn render_certificates(&self, cx: &mut Context<Self>) -> Vec<impl IntoElement + use<>> {
        let options = certificates::options(self.url.product.engine()).iter();
        let rows = options.zip(&self.certificates).enumerate().map(|(index, (option, state))| {
            let choose = Button::new(("choose-certificate", index))
                .outline()
                .label(tr!("Choose…"))
                .accessibility_label(tr!("Choose the file: %{option}", option = tr!(option.label)))
                .on_click(cx.listener(move |form, _, window, cx| {
                    let path_field = form.certificates[index].clone();
                    choose_path(path_field, window, cx);
                }));
            let input = Input::new(state).id(("certificate", index)).aria_label(tr!(option.label));
            let input = h_flex().gap_2().child(div().flex_1().child(input)).child(choose);
            v_form().child(field().label(option.label).child(input))
        });
        rows.collect()
    }

    fn render_parameters(&self, cx: &mut Context<Self>) -> Div {
        let rows = self.parameters.iter().enumerate().map(|(index, parameter)| {
            let remove = Button::new(("remove-parameter", index))
                .ghost()
                .icon(IconName::Trash)
                .tooltip(tr!("Remove"))
                .on_click(cx.listener(move |form, _, window, cx| {
                    form.parameters.remove(index);
                    form.read_details(window, cx);
                }));
            let name =
                Input::new(&parameter.name).id(("parameter-name", index)).aria_label(tr!("Parameter name"));
            let value = Input::new(&parameter.value)
                .id(("parameter-value", index))
                .aria_label(tr!("Parameter value"));
            h_flex()
                .gap_2()
                .child(div().flex_1().child(name))
                .child(div().flex_1().child(value))
                .child(remove)
        });
        let add = left_aligned(Button::new("add-parameter").label(tr!("Add parameter")))
            .on_click(cx.listener(|form, _, window, cx| form.add_parameter("", "", window, cx)));
        v_flex().gap_2().children(rows).child(h_flex().child(add))
    }

    /// What happens to parameters that do not do what someone may expect.
    fn parameter_notes(&self, cx: &App) -> Vec<String> {
        let mut notes = Vec::new();
        let unused = self.url.unused_options();
        if !unused.is_empty() {
            notes.push(tr!("Kept, but Swale does not use: %{unused}.", unused = unused.join(", ")));
        }
        let secret_options = self.all_secret_options(cx);
        if !secret_options.is_empty() {
            let names: Vec<&str> = secret_options.iter().map(|(name, _)| name.as_str()).collect();
            notes.push(tr!(
                "Kept in the %{store} with the password: %{names}.",
                store = tr!(SECRET_STORE),
                names = names.join(", ")
            ));
        }
        notes
    }

    fn render_environments(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        // A choice shows at once, also while the rest of the form is still empty.
        let recognized = || self.connection(cx).ok().and_then(|(connection, _)| connection.environment);
        let shown = self.environment.or_else(recognized);
        let buttons = h_flex().gap_1().children(Environment::ALL.map(|environment| {
            let is_shown = shown == Some(environment);
            let button = Button::new(environment.label());
            let button = if is_shown { button.primary() } else { button.outline() };
            button.small().label(tr!(environment.label())).selected(is_shown).on_click(cx.listener(
                move |form, _, _, cx| {
                    form.environment = Some(environment);
                    cx.notify();
                },
            ))
        }));
        let hint = how_changes_run(shown);
        let hint = div().text_xs().text_color(cx.theme().muted_foreground).child(hint);
        v_form().child(field().label(tr!("Environment")).child(v_flex().gap_1().child(buttons).child(hint)))
    }

    /// Shown only after the password was held back.
    fn render_plain_password(&self, cx: &mut Context<Self>) -> Div {
        let require = Button::new("require-tls").outline().small().label(tr!("Require TLS")).on_click(
            cx.listener(|form, _, window, cx| {
                form.url.requires_tls = true;
                form.offers_plain_password = false;
                form.error = None;
                form.show_url(window, cx);
            }),
        );
        let allow = Checkbox::new("plain-password")
            .label(tr!("Send the password without encryption. Anyone on the way can read it."))
            .checked(self.allows_plain_password)
            .on_change(cx.listener(|form, checked, _, cx| {
                form.allows_plain_password = *checked;
                cx.notify();
            }));
        v_flex().gap_3().child(h_flex().child(require)).child(allow)
    }
}

/// A quiet button whose text stands under the fields, not its padding.
fn left_aligned(button: Button) -> Button {
    button.ghost().small().ml(px(-7.))
}

fn choose_path(field: Entity<InputState>, window: &mut Window, cx: &mut Context<ConnectForm>) {
    let options = PathPromptOptions { files: true, directories: false, multiple: false, prompt: None };
    let chosen = cx.prompt_for_paths(options);
    cx.spawn_in(window, async move |form, cx| {
        if let Ok(Ok(Some(paths))) = chosen.await
            && let Some(path) = paths.first().and_then(|path| path.to_str())
        {
            _ = form.update_in(cx, |form, window, cx| {
                set_text(&field, path, window, cx);
                form.read_details(window, cx);
            });
        }
    })
    .detach();
}

fn text_field(id: &'static str, label: impl Into<SharedString>, state: &Entity<InputState>) -> Field {
    let label = label.into();
    field().label(label.clone()).child(Input::new(state).id(id).aria_label(label))
}

impl Render for ConnectForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let working_on = self.working.as_ref().map(|(purpose, _)| *purpose);
        let is_working = working_on.is_some();
        let is_file = self.url.product.engine().is_file();
        let muted = cx.theme().muted_foreground;
        let has_url = connection_url::parse(&self.last_url_text).is_some();
        let found = h_flex().flex_1().min_w_0().gap_2().text_sm().text_color(muted);
        let found = if has_url {
            found.child(product_icon(self.url.product).small()).child(self.url.product.label())
        } else {
            found.child(tr!("No URL? Fill in the details."))
        };
        // With the details below it, the buttons would leave the screen.
        let offers_local = self.last_url_text.is_empty() && !self.shows_details;
        let local_databases = self.local_databases.as_ref().filter(|_| offers_local);
        let local_databases = local_databases.map(|(list, _)| list.clone());
        let toggle_label = if self.shows_details { tr!("Use a URL") } else { tr!("Details") };
        let toggle = Button::new("details").ghost().small().label(toggle_label).on_click(cx.listener(
            |form, _, window, cx| {
                form.shows_details = !form.shows_details;
                form.first_field(cx).focus(window, cx);
                cx.notify();
            },
        ));
        // Either the URL or the details, since both say the same.
        let address = if self.shows_details {
            let fields = if is_file { self.render_file_field(cx) } else { self.render_server_fields(cx) };
            let product = h_flex().justify_between().child(self.render_product_menu(cx)).child(toggle);
            v_flex().gap_4().child(product).child(fields)
        } else {
            let url = v_form().child(text_field("url", "URL", &self.url_text));
            v_flex().gap_4().child(url).child(h_flex().child(found).child(toggle))
        };
        let small_text = |text: String| div().text_xs().text_color(muted).child(text);
        let save = Button::new("save")
            .outline()
            .label(tr!("Save"))
            .disabled(is_working)
            .on_click(cx.listener(|form, _, _, cx| form.save(cx)));
        let connect = Button::new("connect")
            .primary()
            .label(tr!("Connect"))
            .loading(working_on == Some(Purpose::Connect))
            .disabled(is_working)
            .on_click(cx.listener(|form, _, _, cx| form.connect(cx)));
        let test = Button::new("test")
            .outline()
            .label(tr!("Test"))
            .loading(working_on == Some(Purpose::Test))
            .disabled(is_working)
            .on_click(cx.listener(|form, _, _, cx| form.test(cx)));
        let tested = self.tested.clone().map(|answer| {
            let text = Label::new(answer.clone()).id("test-answer").text_sm();
            div().id("test-status").role(Role::Status).aria_label(answer).child(text)
        });
        let note = if is_file {
            tr!("Changes to the file are reviewed before they run.")
        } else {
            tr!("The password is kept in the %{store}.", store = tr!(SECRET_STORE))
        };
        v_flex()
            .id("connect-form")
            .on_drop(cx.listener(|form, dropped: &ExternalPaths, window, cx| {
                if let Some(path) = dropped.paths().first() {
                    form.fill_file(path, window, cx);
                }
            }))
            .pt_2()
            .gap_4()
            .children(local_databases)
            .child(address)
            .children(self.parameter_notes(cx).into_iter().map(small_text))
            .child(v_form().child(text_field("name", tr!("Name"), &self.name)))
            .child(self.render_environments(cx))
            .children(self.error.clone().map(|error| error_text("connect-error", error, cx)))
            .children(tested)
            .children(self.offers_plain_password.then(|| self.render_plain_password(cx)))
            .child(
                h_flex()
                    .gap_2()
                    .child(small_text(note.to_owned()).flex_1())
                    .child(test)
                    .child(save)
                    .child(connect),
            )
    }
}
