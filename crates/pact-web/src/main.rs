//! The Pact dashboard, running in the browser and talking to pact-server.

mod api;
mod names;
mod pages;
mod push;
mod util;

use dioxus::prelude::*;

use crate::api::{ApiError, Me};
use crate::pages::{Account, Devices, History, Overview, Requests, Rules};

const STYLE: Asset = asset!("/assets/main.css");

fn main() {
    dioxus::launch(App);
}

#[derive(Routable, Clone, PartialEq)]
#[rustfmt::skip]
enum Route {
    #[layout(Shell)]
        #[route("/")]
        Overview {},
        #[route("/history")]
        History {},
        #[route("/rules")]
        Rules {},
        #[route("/requests")]
        Requests {},
        #[route("/devices")]
        Devices {},
        #[route("/account")]
        Account {},
    #[end_layout]
    #[route("/:..segments")]
    NotFound { segments: Vec<String> },
}

/// The query of the address the dashboard was opened at.
pub type OpenedWith = Signal<String>;

/// Who is logged in, shared with every page. `None` shows the login form.
pub type Session = Signal<Option<Me>>;

/// Whose rules and usage the pages show, and everyone there is.
#[derive(Clone, Copy)]
pub struct Viewing {
    pub user: Signal<i64>,
    pub people: Signal<Vec<Me>>,
    /// A group to offer more time for, from a notification's link.
    pub more: Signal<Option<String>>,
    /// The device Today and History show; None for all of them.
    pub device: Signal<Option<String>>,
}

impl Viewing {
    pub fn id(&self) -> i64 {
        (self.user)()
    }

    pub fn name(&self) -> String {
        let id = self.id();
        self.people
            .read()
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
            .unwrap_or_default()
    }
}

pub fn use_viewing() -> Viewing {
    use_context()
}

pub fn use_me() -> Me {
    let session: Session = use_context();
    session
        .read()
        .clone()
        .expect("pages only render when logged in")
}

#[component]
fn App() -> Element {
    let mut session: Session = use_context_provider(|| Signal::new(None));
    // The address's query, read before the router can rewrite it: links from
    // notifications carry `?user=ID&more=GROUP`.
    let mut link: OpenedWith = use_context_provider(|| Signal::new(String::new()));
    let check = use_resource(move || async move {
        let search = document::eval("return location.search")
            .join::<String>()
            .await
            .unwrap_or_default();
        link.set(search);
        api::get::<Me>("/api/me").await
    });
    use_effect(move || {
        if let Some(Ok(me)) = &*check.read() {
            session.set(Some(me.clone()));
        }
    });

    let body = if session.read().is_some() {
        rsx! { Router::<Route> {} }
    } else if check.read().is_none() {
        rsx! { p { class: "loading", "Loading…" } }
    } else {
        rsx! { Login {} }
    };
    rsx! {
        document::Stylesheet { href: STYLE }
        document::Title { "Pact" }
        document::Link { rel: "manifest", href: "/manifest.webmanifest" }
        document::Link { rel: "icon", href: "/icon-192.png", r#type: "image/png" }
        document::Link { rel: "apple-touch-icon", href: "/apple-touch-icon.png" }
        document::Meta { name: "theme-color", content: "#2f6f5e" }
        {body}
    }
}

#[component]
fn Shell() -> Element {
    let mut session: Session = use_context();
    let me = use_me();
    let logout = move |_| async move {
        let _: Result<(), ApiError> = api::post("/api/logout", &()).await;
        session.set(None);
    };
    let role = if me.is_approver() {
        "approver"
    } else {
        "member"
    };
    let my_id = me.id;
    let viewing = use_context_provider(|| Viewing {
        user: Signal::new(my_id),
        people: Signal::new(Vec::new()),
        more: Signal::new(None),
        device: Signal::new(None),
    });
    // Links from notifications: `?user=ID&more=GROUP`, used once.
    let mut link: OpenedWith = use_context();
    use_hook(move || {
        let search = link.peek().clone();
        link.set(String::new());
        let mut user = viewing.user;
        let mut more = viewing.more;
        for (key, value) in util::query_pairs(&search) {
            match key.as_str() {
                "user" => {
                    if let Ok(id) = value.parse() {
                        user.set(id);
                    }
                }
                "more" => more.set(Some(value)),
                _ => {}
            }
        }
    });
    names::provide_names();
    let people = use_resource(|| async { api::get::<Vec<Me>>("/api/users").await });
    use_effect(move || {
        if let Some(Ok(list)) = &*people.read() {
            let mut list = list.clone();
            list.sort_by_key(|p| p.id != my_id);
            let mut target = viewing.people;
            target.set(list);
        }
    });
    let everyone = viewing.people.read().clone();
    let mut chosen = viewing.user;
    rsx! {
        header { class: "top",
            div { class: "brand", "Pact" }
            nav {
                Link { to: Route::Overview {}, active_class: "active", "Today" }
                Link { to: Route::History {}, active_class: "active", "History" }
                Link { to: Route::Rules {}, active_class: "active", "Rules" }
                Link { to: Route::Requests {}, active_class: "active", "Requests" }
                Link { to: Route::Devices {}, active_class: "active", "Devices" }
                Link { to: Route::Account {}, active_class: "active", "Account" }
            }
            div { class: "who",
                span { "{me.name}" }
                span { class: "chip", "{role}" }
                button { class: "link", onclick: logout, "Log out" }
            }
        }
        if everyone.len() > 1 {
            div { class: "people",
                for person in everyone {
                    button {
                        key: "{person.id}",
                        class: if person.id == chosen() { "person active" } else { "person" },
                        onclick: move |_| chosen.set(person.id),
                        if person.id == my_id { "Me" } else { "{person.name}" }
                    }
                }
            }
        }
        // Remounted for each person, so every page loads their data.
        {
            rsx! {
                main { key: "{chosen}", Outlet::<Route> {} }
            }
        }
    }
}

#[component]
fn Login() -> Element {
    let mut session: Session = use_context();
    let mut name = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut error = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);

    let submit = move |event: FormEvent| async move {
        event.prevent_default();
        busy.set(true);
        let body = serde_json::json!({ "name": name(), "password": password() });
        match api::post::<_, Me>("/api/login", &body).await {
            Ok(me) => session.set(Some(me)),
            Err(ApiError::Unauthenticated) => error.set(Some("Wrong name or password.".into())),
            Err(other) => error.set(Some(other.to_string())),
        }
        busy.set(false);
    };

    rsx! {
        div { class: "login",
            h1 { "Pact" }
            form { class: "card", onsubmit: submit,
                label { "Name"
                    input { autocomplete: "username", value: "{name}",
                        oninput: move |e| name.set(e.value()) }
                }
                label { "Password"
                    input { r#type: "password", autocomplete: "current-password",
                        value: "{password}", oninput: move |e| password.set(e.value()) }
                }
                if let Some(message) = error() {
                    p { class: "error", "{message}" }
                }
                button { r#type: "submit", class: "primary", disabled: busy(), "Log in" }
            }
        }
    }
}

/// Shows a failed request. If the session ended, offers to log in again.
#[component]
pub fn Failure(error: ApiError) -> Element {
    let mut session: Session = use_context();
    rsx! {
        div { class: "card error",
            p { "{error}" }
            if error == ApiError::Unauthenticated {
                button { onclick: move |_| session.set(None), "Log in again" }
            }
        }
    }
}

#[component]
fn NotFound(segments: Vec<String>) -> Element {
    rsx! {
        div { class: "login",
            p { "This page doesn't exist." }
            Link { to: Route::Overview {}, "Go to today" }
        }
    }
}
