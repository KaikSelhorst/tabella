//! "Users": the server's accounts, what each may do, and the dialogs that change them. Every
//! change shows its SQL before it runs; passwords are masked there and never reach the history.

use super::*;
use crate::ui::theme::A11y;

use eframe::egui::RichText;

use crate::app::{UserDialog, UsersState};
use crate::db::Kind;
use crate::users::{self, Account, GrantSpec, NewUser, Password, Scope, UsersView};

pub(super) fn users_tab(ui: &mut egui::Ui, tab: &mut Tab, cx: &mut Cx) {
    let s = cx.s;
    let t = theme::tokens();
    let kind = s.cfg.kind;
    let busy = tab.busy();
    let picked = picked_account(tab, kind);
    let revoke_sql = revoke_of_selection(tab, kind);
    let read_only = s.cfg.read_only;
    let TabKind::Users(st) = &mut tab.kind else {
        return;
    };
    let mut switch_to = None;
    let mut refresh = false;
    egui::Frame::new()
        .fill(t.background)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(theme::icon(icon::USERS).size(15.0).color(t.muted_foreground));
                match &st.view {
                    UsersView::List => {
                        ui.label(RichText::new("Users").color(t.foreground));
                    }
                    UsersView::Privileges(account) => {
                        let back =
                            theme::icon_text(icon::ARROW_LEFT, "Users", t.muted_foreground, t.foreground);
                        if ui
                            .button(back)
                            .on_hover_text("Back to the list of users")
                            .clicked()
                        {
                            switch_to = Some(UsersView::List);
                        }
                        ui.label(RichText::new("/").color(t.subtle));
                        ui.label(RichText::new(account.label()).monospace().color(t.foreground));
                    }
                }
                if busy {
                    ui.spinner();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let refresh_btn = theme::icon_text(
                        icon::ARROWS_CLOCKWISE,
                        "Refresh",
                        t.muted_foreground,
                        t.foreground,
                    );
                    if ui.add_enabled(!busy, egui::Button::new(refresh_btn)).clicked() {
                        refresh = true;
                    }
                    ui.separator();
                    // Changes: refused up front on a read-only connection (the server would too).
                    ui.add_enabled_ui(!busy && !read_only, |ui| {
                        if let Some(d) = action_buttons(ui, st, kind, picked.as_ref(), revoke_sql.as_deref())
                        {
                            st.dialog = Some(d);
                        }
                    })
                    .response
                    .on_disabled_hover_text(if read_only {
                        "The connection is read-only"
                    } else {
                        "Wait for the list"
                    });
                    if let (UsersView::List, Some(account)) = (&st.view, &picked)
                        && ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(theme::icon_text(
                                    icon::KEY,
                                    "Privileges",
                                    t.muted_foreground,
                                    t.foreground,
                                )),
                            )
                            .on_hover_text("What this user may do")
                            .clicked()
                    {
                        switch_to = Some(UsersView::Privileges(account.clone()));
                    }
                });
            });
        });
    if let Some(view) = switch_to {
        st.view = view;
        st.outcome = None;
        tab.result = None;
        tab.selected = None;
        tab.anchor = None;
        tab.error = None;
        app::refresh_users(tab, s);
    } else if refresh {
        app::refresh_users(tab, s);
    }
    let TabKind::Users(st) = &mut tab.kind else {
        return;
    };
    match &st.outcome {
        Some(Ok(done)) => success_banner(ui, done),
        Some(Err(e)) => error_banner(ui, e),
        None => {}
    }
    if let (UsersView::Privileges(_), Kind::Postgres) = (&st.view, kind) {
        note(
            ui,
            &format!(
                "Schemas, tables and sequences of this database ({}); every database the role can \
                 reach; and the roles it is a member of, whose rights it shares. An owner may do \
                 everything with what it owns, and a superuser with anything.",
                s.current_db
            ),
        );
    }
    let action = st
        .dialog
        .as_mut()
        .and_then(|d| dialog(ui.ctx(), tab.id, d, kind, s));
    match action {
        Some(DialogAction::Run { stmts, done, failed }) => {
            st.dialog = None;
            app::change_users(tab, s, stmts, done, failed);
        }
        Some(DialogAction::Open(sql)) => {
            st.dialog = None;
            cx.request = Some(Request::Sql(sql));
        }
        Some(DialogAction::Close) => st.dialog = None,
        None => {}
    }
    result_area(ui, tab, cx, false);
}

/// The account of the selected row, in the list of users.
fn picked_account(tab: &Tab, kind: Kind) -> Option<Account> {
    let TabKind::Users(st) = &tab.kind else {
        return None;
    };
    if st.view != UsersView::List {
        return None;
    }
    let (row, _) = tab.selected?;
    let r = tab.result.as_ref()?.rows.get(row)?;
    let name = r.first()??.to_owned();
    Some(Account {
        name,
        host: match kind {
            Kind::MySql => Some(r.get(1)??.to_owned()),
            _ => None,
        },
    })
}

/// REVOKE for the selected row of a user's privileges (`None` if it can't be taken back).
fn revoke_of_selection(tab: &Tab, kind: Kind) -> Option<String> {
    let TabKind::Users(st) = &tab.kind else {
        return None;
    };
    let UsersView::Privileges(account) = &st.view else {
        return None;
    };
    let (row, _) = tab.selected?;
    let r = tab.result.as_ref()?.rows.get(row)?;
    let cells: Vec<Option<&str>> = r.iter().collect();
    users::revoke(kind, account, &cells)
}

/// The account the buttons act on: the selected row's, or the one whose privileges are shown.
fn target<'a>(st: &'a UsersState, picked: Option<&'a Account>) -> Option<&'a Account> {
    match &st.view {
        UsersView::List => picked,
        UsersView::Privileges(a) => Some(a),
    }
}

/// New user, Grant, Revoke, Password and Drop: the dialog the clicked one opens.
fn action_buttons(
    ui: &mut egui::Ui,
    st: &UsersState,
    kind: Kind,
    picked: Option<&Account>,
    revoke_sql: Option<&str>,
) -> Option<UserDialog> {
    let t = theme::tokens();
    let mut open = None;
    let button =
        |glyph, label| egui::Button::new(theme::icon_text(glyph, label, t.muted_foreground, t.foreground));
    let account = target(st, picked);
    let pick = "Select a user";
    if let Some(a) = account {
        if ui.add(button(icon::TRASH, "Drop…")).clicked() {
            open = Some(UserDialog::Drop {
                account: a.clone(),
                typed: String::new(),
            });
        }
        if ui.add(button(icon::PASSWORD, "Password…")).clicked() {
            open = Some(UserDialog::Password {
                account: a.clone(),
                password: String::new(),
                confirm: String::new(),
            });
        }
    } else {
        ui.add_enabled(false, button(icon::TRASH, "Drop…"))
            .on_disabled_hover_text(pick);
        ui.add_enabled(false, button(icon::PASSWORD, "Password…"))
            .on_disabled_hover_text(pick);
    }
    if let UsersView::Privileges(a) = &st.view
        && ui
            .add_enabled(revoke_sql.is_some(), button(icon::MINUS_CIRCLE, "Revoke…"))
            .on_disabled_hover_text(
                "Select a privilege. An owner's rights, and MySQL's USAGE (the right to log in), can't be revoked",
            )
            .clicked()
    {
        open = Some(UserDialog::Revoke {
            account: a.clone(),
            sql: revoke_sql.unwrap_or_default().to_owned(),
        });
    }
    match account {
        Some(a) => {
            if ui.add(button(icon::PLUS_CIRCLE, "Grant…")).clicked() {
                open = Some(UserDialog::Grant {
                    account: a.clone(),
                    spec: GrantSpec {
                        scope: default_scope(kind),
                        privileges: vec!["SELECT"],
                        grant_option: false,
                        future: false,
                    },
                    all: false,
                });
            }
        }
        None => {
            ui.add_enabled(false, button(icon::PLUS_CIRCLE, "Grant…"))
                .on_disabled_hover_text(pick);
        }
    }
    if st.view == UsersView::List && ui.add(button(icon::USER_PLUS, "New user…")).clicked() {
        open = Some(UserDialog::New(NewUser::new()));
    }
    open
}

/// Postgres: every table of a schema; MySQL: a database. Their names are filled in by the form.
fn default_scope(kind: Kind) -> Scope {
    match kind {
        Kind::Postgres => Scope::AllTables(String::new()),
        _ => Scope::Database(String::new()),
    }
}

fn success_banner(ui: &mut egui::Ui, text: &str) {
    let t = theme::tokens();
    egui::Frame::new()
        .fill(theme::mix(t.info, 0.12, t.background))
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(text).color(t.info)).wrap());
        });
}

fn note(ui: &mut egui::Ui, text: &str) {
    let t = theme::tokens();
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(12, 2))
        .show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).size(12.0).color(t.subtle)).wrap());
        });
}

enum DialogAction {
    Run {
        stmts: Vec<String>,
        done: String,
        failed: String,
    },
    Open(String),
    Close,
}

/// What a dialog would run, as shown (passwords masked) and as sent; `Err` says what's missing.
struct Plan {
    shown: String,
    send: Result<Vec<String>, String>,
    verb: &'static str,
    destructive: bool,
    /// Statements without a password can also go to an editor.
    openable: bool,
    done: String,
    failed: String,
}

fn dialog(
    ctx: &egui::Context,
    tab_id: u64,
    d: &mut UserDialog,
    kind: Kind,
    s: &Session,
) -> Option<DialogAction> {
    let t = theme::tokens();
    let mut action = None;
    // One id per kind of dialog: a modal keeps the size it last had.
    let modal = theme::modal(egui::Id::unique((
        "users_dialog",
        tab_id,
        std::mem::discriminant(d),
    )))
    .frame(theme::modal_frame(16))
    .show(ctx, |ui| {
        ui.set_width(500.0);
        let plan = form(ui, d, kind, s);
        ui.add_space(8.0);
        egui::Frame::new()
            .fill(t.sidebar)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let job = syntax::highlight(&plan.shown, &egui::FontId::monospace(12.0));
                ui.add(egui::Label::new(job).wrap());
            });
        let missing = plan.send.as_ref().err().filter(|m| !m.is_empty());
        if let Some(m) = missing {
            ui.add_space(4.0);
            ui.label(RichText::new(m).size(12.0).color(t.warning));
        }
        ui.add_space(12.0);
        // One row tall: a right-to-left layout takes all the height left, which the modal
        // would then keep.
        let row = egui::vec2(ui.available_width(), 28.0);
        ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
            let go = if plan.destructive {
                danger_button(plan.verb)
            } else {
                theme::primary_button(None, plan.verb)
            };
            if ui.add_enabled(plan.send.is_ok(), go).clicked()
                && let Ok(stmts) = &plan.send
            {
                action = Some(DialogAction::Run {
                    stmts: stmts.clone(),
                    done: plan.done.clone(),
                    failed: plan.failed.clone(),
                });
            }
            if ui.add(theme::outline_button("Cancel")).clicked() {
                action = Some(DialogAction::Close);
            }
            if plan.openable
                && ui
                    .add_enabled(plan.send.is_ok(), theme::outline_button("Open in editor"))
                    .on_hover_text("To change it or run it later")
                    .clicked()
            {
                action = Some(DialogAction::Open(format!("{};\n", plan.shown)));
            }
        });
    });
    if action.is_none() && modal.should_close() {
        action = Some(DialogAction::Close);
    }
    action
}

fn heading(ui: &mut egui::Ui, glyph: &str, title: &str, color: egui::Color32) {
    let t = theme::tokens();
    ui.horizontal(|ui| {
        ui.label(theme::icon(glyph).size(16.0).color(color));
        ui.label(RichText::new(title).size(15.0).color(t.foreground));
    });
    ui.add_space(8.0);
}

/// A labelled one-line field in the dialog's grid.
fn field(ui: &mut egui::Ui, label: &str, value: &mut String, password: bool, hint: &str) {
    let l = ui.label(label);
    ui.add(
        TextEdit::singleline(value)
            .password(password)
            .hint_text(hint)
            .desired_width(300.0),
    )
    .labelled_by(l.id);
    ui.end_row();
}

/// Draws the dialog's fields and works out what it would run.
fn form(ui: &mut egui::Ui, d: &mut UserDialog, kind: Kind, s: &Session) -> Plan {
    let t = theme::tokens();
    match d {
        UserDialog::New(u) => {
            heading(ui, icon::USER_PLUS, "New user", t.accent_text);
            egui::Grid::new("new_user")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    field(ui, "Name", &mut u.name, false, "e.g. reporting");
                    if kind == Kind::MySql {
                        field(
                            ui,
                            "Host",
                            &mut u.host,
                            false,
                            "% = anywhere, localhost = this machine",
                        );
                    }
                    field(ui, "Password", &mut u.password, true, "");
                    field(ui, "Repeat", &mut u.confirm, true, "");
                    if kind == Kind::Postgres {
                        ui.label("");
                        ui.checkbox(&mut u.login, "Can log in").on_hover_text(
                            "Without it, a group role: grant it to users to give them its rights",
                        );
                        ui.end_row();
                        ui.label("May");
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut u.create_db, "create databases");
                            ui.checkbox(&mut u.create_role, "create roles");
                            ui.checkbox(&mut u.superuser, "do anything (superuser)");
                        });
                        ui.end_row();
                    }
                });
            let account = u.account(kind);
            let shown = users::create_user(kind, u, Password::Masked).unwrap_or_default();
            let send = if u.name.trim().is_empty() {
                Err("Give the user a name".into())
            } else if kind == Kind::MySql && u.host.trim().is_empty() {
                Err("Say where it may connect from (% for anywhere)".into())
            } else if u.password != u.confirm {
                Err("The passwords don't match".into())
            } else {
                users::create_user(kind, u, Password::Real(&u.password)).map(|sql| vec![sql])
            };
            Plan {
                shown,
                send,
                verb: "Create",
                destructive: false,
                openable: false,
                done: format!("{} created", account.label()),
                failed: format!("Couldn't create {}", account.label()),
            }
        }
        UserDialog::Password {
            account,
            password,
            confirm,
        } => {
            heading(
                ui,
                icon::PASSWORD,
                &format!("New password for {}", account.label()),
                t.accent_text,
            );
            egui::Grid::new("user_password")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    field(ui, "Password", password, true, "");
                    field(ui, "Repeat", confirm, true, "");
                });
            if kind == Kind::Postgres {
                ui.label(
                    RichText::new("Sent as a SCRAM hash, like psql's \\password: the server never sees it.")
                        .size(12.0)
                        .color(t.subtle),
                );
            }
            let send = if password.is_empty() {
                Err(String::new())
            } else if password != confirm {
                Err("The passwords don't match".into())
            } else {
                users::set_password(kind, account, Password::Real(password)).map(|sql| vec![sql])
            };
            Plan {
                shown: users::set_password(kind, account, Password::Masked).unwrap_or_default(),
                send,
                verb: "Change password",
                destructive: false,
                openable: false,
                done: format!("Password of {} changed", account.label()),
                failed: format!("Couldn't change the password of {}", account.label()),
            }
        }
        UserDialog::Grant { account, spec, all } => {
            heading(
                ui,
                icon::PLUS_CIRCLE,
                &format!("Grant to {}", account.label()),
                t.accent_text,
            );
            grant_form(ui, spec, all, kind, s);
            let mut sent = spec.clone();
            if *all {
                sent.privileges.clear();
            }
            let stmts = users::grant(kind, account, &sent);
            let named = match &spec.scope {
                Scope::Server => true,
                Scope::Database(n) | Scope::Schema(n) | Scope::AllTables(n) => !n.trim().is_empty(),
                Scope::Table(sc, tb) => !sc.trim().is_empty() && !tb.trim().is_empty(),
            };
            let send = if !named {
                Err("Pick where".into())
            } else if !*all && spec.privileges.is_empty() {
                Err("Tick at least one privilege".into())
            } else {
                Ok(stmts.clone())
            };
            Plan {
                shown: stmts.join(";\n"),
                send,
                verb: "Grant",
                destructive: false,
                openable: true,
                done: format!("Granted to {}", account.label()),
                failed: format!("Couldn't grant to {}", account.label()),
            }
        }
        UserDialog::Revoke { account, sql } => {
            heading(
                ui,
                icon::MINUS_CIRCLE,
                &format!("Revoke from {}", account.label()),
                t.destructive,
            );
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Takes these rights away. Ones the user has through a role it is a member of \
                         (or PUBLIC) stay.",
                    )
                    .color(t.muted_foreground),
                )
                .wrap(),
            );
            Plan {
                shown: sql.clone(),
                send: Ok(vec![sql.clone()]),
                verb: "Revoke",
                destructive: true,
                openable: true,
                done: format!("Revoked from {}", account.label()),
                failed: format!("Couldn't revoke from {}", account.label()),
            }
        }
        UserDialog::Drop { account, typed } => {
            heading(
                ui,
                icon::WARNING,
                &format!("Drop {}", account.label()),
                t.destructive,
            );
            let text = match kind {
                Kind::Postgres => {
                    "The role is deleted. The server refuses while it owns objects or holds rights \
                     anywhere: REASSIGN OWNED BY and DROP OWNED BY (in each database) clear those first."
                }
                _ => "The account is deleted; its sessions open now go on until they end.",
            };
            ui.add(egui::Label::new(RichText::new(text).color(t.destructive)).wrap());
            ui.add_space(4.0);
            let prompt = ui.label(
                RichText::new(format!("Type {} to confirm:", account.name))
                    .size(12.0)
                    .color(t.subtle),
            );
            ui.add(
                TextEdit::singleline(typed)
                    .font(egui::FontId::monospace(12.5))
                    .desired_width(f32::INFINITY),
            )
            .labelled_by(prompt.id);
            let sql = users::drop_user(kind, account);
            Plan {
                shown: sql.clone(),
                send: if typed.trim() == account.name {
                    Ok(vec![sql])
                } else {
                    Err(String::new())
                },
                verb: "Drop",
                destructive: true,
                openable: true,
                done: format!("{} dropped", account.label()),
                failed: format!("Couldn't drop {}", account.label()),
            }
        }
    }
}

/// Where (scope and the names in it) and which privileges.
fn grant_form(ui: &mut egui::Ui, spec: &mut GrantSpec, all: &mut bool, kind: Kind, s: &Session) {
    let t = theme::tokens();
    let here = match kind {
        Kind::Postgres if !s.current_schema.is_empty() => s.current_schema.clone(),
        Kind::Postgres => "public".to_string(),
        _ => s.current_db.clone(),
    };
    // The names a scope starts with: where the session is.
    let fresh = |which: u8| match which {
        0 => Scope::Server,
        1 => Scope::Database(s.current_db.clone()),
        2 => Scope::Schema(here.clone()),
        3 => Scope::AllTables(here.clone()),
        _ => Scope::Table(here.clone(), String::new()),
    };
    let which = |scope: &Scope| match scope {
        Scope::Server => 0,
        Scope::Database(_) => 1,
        Scope::Schema(_) => 2,
        Scope::AllTables(_) => 3,
        Scope::Table(..) => 4,
    };
    // Fill in a new dialog's names.
    match &mut spec.scope {
        Scope::AllTables(n) | Scope::Database(n) if n.is_empty() => spec.scope = fresh(which(&spec.scope)),
        _ => {}
    }
    let options: &[(u8, &str)] = match kind {
        Kind::Postgres => &[
            (3, "Every table in a schema"),
            (4, "One table"),
            (2, "A schema"),
            (1, "A database"),
        ],
        _ => &[(1, "A database"), (4, "One table"), (0, "Every database")],
    };
    let mut schemas: Vec<String> = s.tables.iter().map(|t| t.schema.clone()).collect();
    schemas.dedup();
    if !schemas.contains(&here) && !here.is_empty() {
        schemas.insert(0, here.clone());
    }
    egui::Grid::new("grant")
        .num_columns(2)
        .spacing([12.0, 8.0])
        .show(ui, |ui| {
            ui.label("On");
            let current = which(&spec.scope);
            let label = options
                .iter()
                .find(|(w, _)| *w == current)
                .map_or("", |(_, l)| *l);
            let mut chosen = None;
            egui::ComboBox::from_id_salt("grant_scope")
                .selected_text(label)
                .width(300.0)
                .show_ui(ui, |ui| {
                    for (w, l) in options {
                        if ui.selectable_label(*w == current, *l).clicked() && *w != current {
                            chosen = Some(*w);
                        }
                    }
                })
                .response
                .named("Scope");
            ui.end_row();
            if let Some(w) = chosen {
                spec.scope = fresh(w);
                spec.privileges = vec![users::privilege_choices(kind, &spec.scope)[0]];
                spec.future = false;
            }
            let tables_in = |schema: &str| -> Vec<String> {
                s.tables
                    .iter()
                    .filter(|t| t.schema == schema)
                    .map(|t| t.name.clone())
                    .collect()
            };
            match &mut spec.scope {
                Scope::Server => {}
                Scope::Database(d) => {
                    ui.label("Database");
                    pick(ui, "grant_db", "Database", d, &s.databases);
                    ui.end_row();
                }
                Scope::Schema(sc) | Scope::AllTables(sc) => {
                    ui.label("Schema");
                    pick(ui, "grant_schema", "Schema", sc, &schemas);
                    ui.end_row();
                }
                Scope::Table(sc, tb) => {
                    // MySQL lists the tables of the database in use only.
                    let (label, places) = match kind {
                        Kind::Postgres => ("Schema", schemas.clone()),
                        _ => ("Database", vec![here.clone()]),
                    };
                    ui.label(label);
                    pick(ui, "grant_place", label, sc, &places);
                    ui.end_row();
                    ui.label("Table");
                    pick(ui, "grant_table", "Table", tb, &tables_in(sc));
                    ui.end_row();
                }
            }
            ui.label("Privileges");
            ui.vertical(|ui| {
                ui.checkbox(all, "All privileges");
                if !*all {
                    ui.horizontal_wrapped(|ui| {
                        ui.set_max_width(320.0);
                        for p in users::privilege_choices(kind, &spec.scope) {
                            let mut on = spec.privileges.contains(p);
                            if ui.checkbox(&mut on, *p).changed() {
                                if on {
                                    spec.privileges.push(p);
                                } else {
                                    spec.privileges.retain(|x| x != p);
                                }
                            }
                        }
                    });
                }
            });
            ui.end_row();
            ui.label("");
            ui.vertical(|ui| {
                if matches!(spec.scope, Scope::AllTables(_)) {
                    ui.checkbox(&mut spec.future, "Also the tables created later")
                        .on_hover_text("ALTER DEFAULT PRIVILEGES: for tables you create from now on");
                }
                ui.checkbox(&mut spec.grant_option, "May grant these to others");
            });
            ui.end_row();
        });
    if matches!(spec.scope, Scope::AllTables(_)) {
        ui.label(
            RichText::new(
                "The tables there now; it also lets the user into the schema, and with INSERT \
                 use its sequences (serial columns need them).",
            )
            .size(12.0)
            .color(t.subtle),
        );
    }
}

/// A name from `options`, or typed when there are none to pick from.
fn pick(ui: &mut egui::Ui, id: &str, name: &str, value: &mut String, options: &[String]) {
    if options.is_empty() {
        ui.add(
            TextEdit::singleline(value)
                .font(egui::FontId::monospace(12.5))
                .desired_width(300.0),
        )
        .named(name);
        return;
    }
    egui::ComboBox::from_id_salt(id)
        .selected_text(RichText::new(value.as_str()).monospace())
        .width(300.0)
        .height(320.0)
        .show_ui(ui, |ui| {
            for o in options {
                if ui
                    .selectable_label(o == value, RichText::new(o).monospace())
                    .clicked()
                {
                    *value = o.clone();
                }
            }
        })
        .response
        .named(name);
}
