use super::*;
use crate::frappe_core::router::frappe_shell_slug;
use crate::frappe_core::state::replace_model_if_changed;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Default)]
pub(super) struct DeskSidebar {
    data: Option<SidebarBoot>,
    pub(super) sections: BTreeMap<String, bool>,
}

pub(super) struct SidebarBoot {
    modules: BTreeMap<String, Value>,
    canonical: Value,
    pages: Value,
    home: String,
    dock: Value,
    apps: Value,
    primary_app: String,
    images: HashMap<String, slint::Image>,
}

#[derive(Default)]
pub(super) struct SidebarAssets {
    sprites: Vec<String>,
    logos: HashMap<String, String>,
}

fn value<'a>(row: &'a Value, field: &str) -> &'a str {
    row[field].as_str().unwrap_or_default()
}

fn checked(row: &Value, field: &str) -> bool {
    matches!(&row[field], Value::Bool(true))
        || row[field].as_i64().is_some_and(|n| n != 0)
        || row[field].as_str() == Some("1")
}

fn items(module: &Value) -> impl Iterator<Item = &Value> {
    module["items"].as_array().into_iter().flatten()
}

fn header_icon(module: &Value) -> String {
    let icon = value(module, "header_icon");
    icon.strip_suffix("-duotone")
        .map_or_else(|| icon.to_owned(), |stem| format!("{stem}-soft"))
}

fn app_logo_path(app: &Value) -> Option<&str> {
    let path = value(app, "app_logo_url").strip_prefix("/assets/")?;
    let safe = path.split('/').all(|part| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
    });
    (safe && path.ends_with(".svg")).then_some(path)
}

pub(super) fn load_assets(client: &ErpClient, boot: &Value) -> SidebarAssets {
    let Some(modules) = boot["module_sidebars"].as_object() else {
        return SidebarAssets::default();
    };
    let apps: BTreeSet<_> = modules
        .values()
        .map(|module| value(module, "app"))
        .filter(|app| !app.is_empty() && *app != "frappe")
        .filter(|app| app.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
        .collect();
    let sprites = client
        .asset_text("assets/frappe/icons/lucide/icons.svg")
        .or_else(|_| client.asset_text("assets/frappe/icons/lucide.svg"))
        .ok()
        .into_iter()
        .chain(
            apps.into_iter()
                .map(|app| format!("assets/{app}/icons/module-icons.svg"))
                .chain(std::iter::once(
                    "assets/frappe/icons/module-icons.svg".to_owned(),
                ))
                .filter_map(|path| client.asset_text(&path).ok()),
        )
        .collect();
    let logos = boot["app_data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|app| {
            let path = app_logo_path(app)?;
            let svg = client.asset_text(&format!("assets/{path}")).ok()?;
            Some((value(app, "app_logo_url").to_owned(), svg))
        })
        .collect();
    SidebarAssets { sprites, logos }
}

impl SidebarBoot {
    pub(super) fn from_boot(boot: &Value) -> Option<Self> {
        let modules = boot["module_sidebars"]
            .as_object()?
            .clone()
            .into_iter()
            .collect();
        Some(Self {
            modules,
            canonical: boot["canonical_shell"].clone(),
            pages: boot["page_info"].clone(),
            home: value(boot, "home_shell").to_owned(),
            dock: boot["dock"].clone(),
            apps: boot["app_data"].clone(),
            primary_app: value(&boot["apps_data"]["apps"][0], "name").to_owned(),
            images: HashMap::new(),
        })
    }

    fn install_images(&mut self, assets: &SidebarAssets) {
        let icons: BTreeSet<_> = self
            .modules
            .values()
            .flat_map(|module| {
                [header_icon(module), value(module, "header_icon").to_owned()]
                    .into_iter()
                    .chain(items(module).map(|row| value(row, "icon").to_owned()))
            })
            .chain(
                self.dock
                    .as_object()
                    .into_iter()
                    .flat_map(|dock| dock.values())
                    .flat_map(|list| list.as_array().into_iter().flatten())
                    .map(|row| value(row, "icon").to_owned()),
            )
            .filter(|icon| !icon.is_empty())
            .collect();
        for icon in icons {
            if let Some(image) = assets
                .sprites
                .iter()
                .find_map(|sprite| super::super::boot::frappe_standalone_icon_svg(sprite, &icon))
                .and_then(|svg| {
                    // Soft dock symbols use the same full-contrast stroke on their
                    // body and their unfilled paths, with a tinted fill underneath.
                    let svg = if icon.ends_with("-soft") {
                        svg.replace(
                            r#"fill-opacity="0.1" stroke="none""#,
                            r#"fill-opacity="0.1""#,
                        )
                    } else {
                        svg
                    };
                    slint::Image::load_from_svg_data(svg.as_bytes()).ok()
                })
            {
                self.images.insert(icon, image);
            }
        }
        for (path, svg) in &assets.logos {
            if let Ok(image) = slint::Image::load_from_svg_data(svg.as_bytes()) {
                self.images.insert(path.clone(), image);
            }
        }
    }

    fn shell_for_workspace(&self, workspace: &str) -> Option<&str> {
        self.modules
            .iter()
            .find(|(_, module)| {
                module["workspaces"]
                    .as_array()
                    .is_some_and(|names| names.iter().any(|name| name.as_str() == Some(workspace)))
            })
            .map(|(name, _)| name.as_str())
    }

    fn lists(&self, shell: &str, kind: &str, target: &str) -> bool {
        self.modules.get(shell).is_some_and(|module| {
            items(module)
                .any(|row| value(row, "link_type") == kind && value(row, "link_to") == target)
        })
    }

    fn canonical_shell(&self, kind: &str, target: &str) -> Option<&str> {
        self.canonical[kind][target]
            .as_str()
            .filter(|shell| self.modules.contains_key(*shell))
    }

    fn shell_for_route<'a>(
        &'a self,
        route: &Route,
        workspace: &str,
        hint: Option<&'a str>,
    ) -> Option<&'a str> {
        if matches!(
            route,
            Route::Login | Route::Counter(_) | Route::Print { .. }
        ) {
            return None;
        }
        if matches!(route, Route::Home { .. }) {
            return self.shell_for_workspace(workspace).or_else(|| {
                self.modules
                    .contains_key(&self.home)
                    .then_some(self.home.as_str())
            });
        }
        let (kind, target) = route_entity(route)?;
        let page = &self.pages[target];
        if kind == "Page" && (checked(page, "system_page") || checked(page, "hide_sidebar")) {
            return None;
        }
        let canonical = self.canonical_shell(kind, target);
        let linked_shell = self
            .modules
            .keys()
            .find(|shell| self.lists(shell, kind, target))
            .map(String::as_str);
        // A bare module slug without a workspace or DocType mounts no Desk page.
        if kind == "DocType"
            && self.modules.contains_key(target)
            && canonical.is_none()
            && linked_shell.is_none()
        {
            return None;
        }
        hint.filter(|shell| {
            self.modules.contains_key(*shell)
                && (self.lists(shell, kind, target)
                    || (kind == "Page" && checked(page, "shared_page"))
                    || canonical.is_some_and(|canonical| {
                        value(&self.modules[*shell], "app")
                            == value(&self.modules[canonical], "app")
                    }))
        })
        .or(canonical)
        .or(linked_shell)
        .or_else(|| hint.filter(|shell| self.modules.contains_key(*shell)))
        .or_else(|| {
            self.modules
                .contains_key(&self.home)
                .then_some(self.home.as_str())
        })
    }

    fn image(&self, icon: &str) -> slint::Image {
        self.images.get(icon).cloned().unwrap_or_default()
    }

    fn dock_app<'a>(&'a self, shell: Option<&str>) -> &'a str {
        shell
            .and_then(|name| self.modules.get(name))
            .map(|module| value(module, "app"))
            .filter(|app| self.dock.get(app).is_some())
            .unwrap_or(&self.primary_app)
    }

    fn dock_rows(&self, shell: Option<&str>) -> Vec<DeskSidebarModule> {
        let app = self.dock_app(shell);
        let mut seen = BTreeSet::new();
        let mut rows = Vec::new();
        for row in self.dock[app].as_array().into_iter().flatten() {
            if checked(row, "hidden") {
                continue;
            }
            let link_type = value(row, "link_type");
            let link_to = value(row, "link_to");
            let name = match link_type {
                "Sidebar" => link_to,
                "Workspace" => self.shell_for_workspace(link_to).unwrap_or_default(),
                _ => continue,
            };
            let Some(module) = self.modules.get(name) else {
                continue;
            };
            if link_type == "Sidebar" && self.landing(name).is_none() {
                continue;
            }
            if !seen.insert(format!("{link_type}|{link_to}")) {
                continue;
            }
            let label = if value(row, "title").is_empty() {
                if link_type == "Workspace" {
                    link_to
                } else {
                    value(module, "label")
                }
            } else {
                value(row, "title")
            };
            rows.push(DeskSidebarModule {
                name: name.into(),
                label: label.into(),
                icon: self.image(value(row, "icon")),
                active: shell == Some(name),
                link_type: link_type.into(),
                link_to: link_to.into(),
            });
        }
        rows
    }

    fn app_logo(&self, name: &str) -> slint::Image {
        self.apps
            .as_array()
            .into_iter()
            .flatten()
            .find(|app| value(app, "app_name") == name)
            .map(|app| self.image(value(app, "app_logo_url")))
            .unwrap_or_default()
    }

    fn apps(&self) -> Vec<DeskSidebarModule> {
        let mut apps: Vec<_> = self
            .apps
            .as_array()
            .into_iter()
            .flatten()
            .filter(|app| checked(app, "on_apps_screen") && !value(app, "app_route").is_empty())
            .collect();
        apps.sort_by_key(|app| app["sequence_id"].as_i64().unwrap_or_default());
        apps.into_iter()
            .map(|app| DeskSidebarModule {
                name: value(app, "app_route").into(),
                label: value(app, "app_title").into(),
                icon: self.image(value(app, "app_logo_url")),
                active: false,
                link_type: "".into(),
                link_to: "".into(),
            })
            .collect()
    }

    fn landing(&self, shell: &str) -> Option<&Value> {
        self.modules.get(shell).and_then(|module| {
            items(module).find(|row| {
                value(row, "type") == "Link"
                    && (!value(row, "link_to").is_empty() || !value(row, "url").is_empty())
            })
        })
    }
}

fn route_entity(route: &Route) -> Option<(&str, &str)> {
    match route {
        Route::Report { name } => Some(("Report", name)),
        Route::NamedDashboard { name } => Some(("Dashboard", name)),
        Route::Page { page } => Some(("Page", page)),
        Route::Home { workspace } => Some(("Workspace", workspace)),
        route => route_doctype(route).map(|doctype| ("DocType", doctype)),
    }
}

fn section_key(shell: &str, row: &Value) -> String {
    format!("{shell}/{}", value(row, "label"))
}

fn active_row(rows: &[&Value], entity: Option<(&str, &str)>) -> Option<usize> {
    let (kind, name) = entity.filter(|(_, name)| !name.is_empty())?;
    rows.iter().position(|row| {
        value(row, "link_type") == kind
            && value(row, "link_to") == name
            && value(row, "filters").is_empty()
            && value(row, "route").is_empty()
    })
}

impl DeskSidebar {
    pub(super) fn install(&mut self, boot: Option<&Value>, assets: &SidebarAssets) {
        self.data = boot.and_then(SidebarBoot::from_boot);
        if let Some(data) = &mut self.data {
            data.install_images(assets);
        }
    }

    pub(super) fn current_shell<'a>(&'a self, desk: &'a FullDeskControllers) -> Option<&'a str> {
        let route = desk.router.current();
        let workspace = match route {
            Route::Home { workspace } if !workspace.is_empty() => workspace.as_str(),
            _ => desk.workspace.workspace.active_workspace.as_str(),
        };
        self.data
            .as_ref()?
            .shell_for_route(route, workspace, desk.router.current_shell())
    }

    pub(super) fn project(&self, app: &AppWindow, desk: &FullDeskControllers) {
        app.set_desk_sidebar_loaded(self.data.is_some());
        let Some(data) = &self.data else {
            return;
        };
        let shell = self.current_shell(desk);
        let module = shell.and_then(|shell| data.modules.get(shell));
        let route = desk.router.current();
        app.set_desk_sidebar_desktop(matches!(route, Route::Page { page } if page == "desktop"));
        app.set_desk_sidebar_hidden(module.is_none());
        app.set_desk_sidebar_title(module.map(|m| value(m, "label")).unwrap_or_default().into());
        let header = module.map(header_icon).unwrap_or_default();
        app.set_desk_sidebar_icon_name(header.as_str().into());
        app.set_desk_sidebar_icon(data.image(&header));
        app.set_desk_sidebar_logo(data.app_logo(data.dock_app(shell)));
        // List and form routes for the same DocType usually have the same
        // navigation. Keep Slint's repeater instances when the rows match.
        replace_model_if_changed(app.get_desk_sidebar_dock(), data.dock_rows(shell), |model| {
            app.set_desk_sidebar_dock(model);
        });
        replace_model_if_changed(app.get_desk_sidebar_apps(), data.apps(), |model| {
            app.set_desk_sidebar_apps(model);
        });
        let entity = match route {
            Route::Home { workspace } if workspace.is_empty() => Some((
                "Workspace",
                desk.workspace.workspace.active_workspace.as_str(),
            )),
            _ => route_entity(route),
        };
        let rows = shell
            .zip(module)
            .map(|(shell, module)| self.rows(data, shell, module, entity))
            .unwrap_or_default();
        replace_model_if_changed(app.get_desk_sidebar_rows(), rows, |model| {
            app.set_desk_sidebar_rows(model);
        });
    }

    pub(super) fn active_section(&self, desk: &FullDeskControllers) -> Option<String> {
        let shell = self.current_shell(desk)?;
        let module = self.data.as_ref()?.modules.get(shell)?;
        let rows: Vec<_> = items(module).collect();
        let active = active_row(&rows, route_entity(desk.router.current()))?;
        if !checked(rows[active], "child") {
            return None;
        }
        let section = rows[..active]
            .iter()
            .rev()
            .find(|row| value(row, "type") == "Section Break")?;
        Some(section_key(shell, section))
    }

    fn rows(
        &self,
        data: &SidebarBoot,
        shell: &str,
        module: &Value,
        entity: Option<(&str, &str)>,
    ) -> Vec<DeskSidebarRow> {
        let rows: Vec<_> = items(module).collect();
        let active = active_row(&rows, entity);
        let mut section_open = None;
        let mut result = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let section = value(row, "type") == "Section Break";
            let child = !section && checked(row, "child") && section_open.is_some();
            if child && section_open == Some(false) {
                continue;
            }
            let collapsible =
                section && (row["collapsible"].is_null() || checked(row, "collapsible"));
            let active_child = active.is_some_and(|active| {
                active > index
                    && rows[index + 1..=active]
                        .iter()
                        .all(|row| checked(row, "child") && value(row, "type") != "Section Break")
            });
            let expanded = section
                && (!collapsible
                    || self
                        .sections
                        .get(&section_key(shell, row))
                        .copied()
                        .unwrap_or(active_child || !checked(row, "keep_closed")));
            if section {
                section_open = Some(expanded);
            }
            let icon_name = value(row, "icon");
            result.push(DeskSidebarRow {
                index: index as i32,
                label: value(row, "label").into(),
                icon: data.image(icon_name),
                icon_name: icon_name.into(),
                active: Some(index) == active,
                indent: i32::from(child),
                section,
                collapsible,
                expanded,
            });
        }
        result
    }
}

pub(super) fn bind(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    app.on_desk_sidebar_app_selected({
        let (app, state, desk) = (app.as_weak(), state.clone(), desk.clone());
        move |path| {
            desk_services::open_desk_link(
                &app.unwrap(),
                &mut state.borrow_mut(),
                &mut desk.borrow_mut(),
                path.as_str(),
            );
        }
    });
    app.on_desk_sidebar_module_selected({
        let (app, state, desk) = (app.as_weak(), state.clone(), desk.clone());
        move |shell, link_type, link_to| {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            if link_type == "Workspace" {
                desk.next_sidebar_shell = Some(Some(shell.to_string()));
                load_desk_route(
                    &app,
                    &mut state.borrow_mut(),
                    &mut desk,
                    Route::Home {
                        workspace: link_to.to_string(),
                    },
                    true,
                );
                return;
            }
            let Some(row) = desk
                .sidebar
                .data
                .as_ref()
                .and_then(|boot| boot.landing(shell.as_str()))
                .cloned()
            else {
                return;
            };
            follow(
                &app,
                &mut state.borrow_mut(),
                &mut desk,
                shell.as_str(),
                &row,
            );
        }
    });
    app.on_desk_sidebar_row_selected({
        let (app, state, desk) = (app.as_weak(), state.clone(), desk.clone());
        move |index, expanded| {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            let Some(shell) = desk.sidebar.current_shell(&desk).map(str::to_owned) else {
                return;
            };
            let Some(row) = desk
                .sidebar
                .data
                .as_ref()
                .and_then(|data| data.modules.get(&shell))
                .and_then(|module| items(module).nth(index as usize))
                .cloned()
            else {
                return;
            };
            if value(&row, "type") == "Section Break" {
                desk.sidebar
                    .sections
                    .insert(section_key(&shell, &row), !expanded);
                desk.sidebar.project(&app, &desk);
            } else {
                follow(&app, &mut state.borrow_mut(), &mut desk, &shell, &row);
            }
        }
    });
}

fn follow(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    shell: &str,
    row: &Value,
) {
    let name = value(row, "link_to").to_owned();
    let route = match value(row, "link_type") {
        "Workspace" => Route::Home { workspace: name },
        "DocType" => Route::List { doctype: name },
        "Report" => Route::Report { name },
        "Dashboard" => Route::NamedDashboard { name },
        "Page" => resolve_desk_path(&format!("/app/{name}"), state, desk)
            .unwrap_or(Route::Page { page: name }),
        "URL" => {
            desk_services::open_desk_link(app, state, desk, value(row, "url"));
            return;
        }
        _ => return,
    };
    desk.next_sidebar_shell = Some(Some(shell.to_owned()));
    load_desk_route(app, state, desk, route, true);
}

pub(super) fn shell_from_path(boot: Option<&Value>, path: &str) -> Option<String> {
    let mut segments = path.split('?').next()?.trim_matches('/').split('/');
    if !matches!(segments.next(), Some("app" | "desk")) {
        return None;
    }
    let prefix = segments.next()?;
    segments.next()?;
    boot?["module_sidebars"]
        .as_object()?
        .keys()
        .find(|name| frappe_shell_slug(name) == prefix)
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn boot() -> Value {
        json!({
            "home_shell": "Setup",
            "canonical_shell": {
                "DocType": {"Sales Invoice": "Accounts"},
                "Report": {"General Ledger": "Accounts"}
            },
            "module_sidebars": {
                "Accounts": {
                    "app": "erpnext", "label": "Accounts", "header_icon": "calculator-duotone",
                    "workspaces": ["Accounting"],
                    "items": [
                        {"type": "Link", "label": "Home", "link_type": "Workspace", "link_to": "Accounting", "icon": "house"},
                        {"type": "Section Break", "label": "Reports", "icon": "sheet", "collapsible": 1, "keep_closed": 1},
                        {"type": "Link", "label": "General Ledger", "link_type": "Report", "link_to": "General Ledger", "child": 1}
                    ]
                },
                "Selling": {
                    "app": "erpnext", "label": "Selling", "workspaces": ["Selling"],
                    "items": [
                        {"type": "Link", "label": "Sales Invoice", "link_type": "DocType", "link_to": "Sales Invoice", "icon": "receipt-text"}
                    ]
                },
                "Setup": {"app": "erpnext", "label": "Setup", "workspaces": ["Home"]}
            }
        })
    }

    #[test]
    fn dock_workspace_entries_keep_their_workspace_target() {
        let mut boot = boot();
        boot["dock"] = json!({
            "erpnext": [
                {"link_type": "Workspace", "link_to": "Selling", "title": "Selling", "icon": "selling"}
            ]
        });
        let data = SidebarBoot::from_boot(&boot).unwrap();
        let rows = data.dock_rows(Some("Accounts"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name.as_str(), "Selling");
        assert_eq!(rows[0].link_type.as_str(), "Workspace");
        assert_eq!(rows[0].link_to.as_str(), "Selling");
    }

    #[test]
    fn route_uses_the_workspace_or_canonical_shell_and_respects_an_explicit_shell() {
        let boot = boot();
        let data = SidebarBoot::from_boot(&boot).unwrap();
        let home = Route::Home {
            workspace: "Accounting".to_owned(),
        };
        let invoice = Route::Form {
            doctype: "Sales Invoice".to_owned(),
            name: "INV-1".to_owned(),
        };
        assert_eq!(
            data.shell_for_route(&home, "Accounting", None),
            Some("Accounts")
        );
        assert_eq!(data.shell_for_route(&invoice, "", None), Some("Accounts"));
        assert_eq!(
            data.shell_for_route(&invoice, "", Some("Selling")),
            Some("Selling")
        );
        assert_eq!(
            shell_from_path(Some(&boot), "/desk/selling/sales-invoice/INV-1").as_deref(),
            Some("Selling")
        );
        assert_eq!(
            data.shell_for_route(&Route::Counter(0), "", Some("Selling")),
            None
        );
    }

    #[test]
    fn projection_preserves_boot_order_icons_and_section_defaults() {
        let data = SidebarBoot::from_boot(&boot()).unwrap();
        let module = &data.modules["Accounts"];
        let mut sidebar = DeskSidebar::default();
        let rows = sidebar.rows(&data, "Accounts", module, Some(("Workspace", "Accounting")));
        assert_eq!(header_icon(module), "calculator-soft");
        assert_eq!(
            rows.iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            ["Home", "Reports"]
        );
        assert!(rows[0].active);
        assert_eq!(rows[0].icon_name.as_str(), "house");
        assert!(!rows[1].expanded);

        let rows = sidebar.rows(
            &data,
            "Accounts",
            module,
            Some(("Report", "General Ledger")),
        );
        assert!(rows[1].expanded);
        assert!(rows[2].active);
        assert_eq!(rows[2].indent, 1);

        sidebar.sections.insert("Accounts/Reports".to_owned(), true);
        let rows = sidebar.rows(&data, "Accounts", module, Some(("Workspace", "Accounting")));
        assert!(rows[1].expanded);
        assert!(!rows[2].active);
    }

    #[test]
    fn list_and_form_reuse_the_same_sidebar_rows() {
        use super::super::desktop_test_support::{run_ui, DeskFixture};

        run_ui(|_| {
            let url = "http://127.0.0.1:1";
            let list = Route::List { doctype: "Sales Invoice".into() };
            let store =
                crate::app_state::session_store(std::path::Path::new("fixture-state.json"), true);
            let fixture = DeskFixture::new(url, store, list.clone());
            let app = &fixture.app;
            let mut desk = fixture.desk.borrow_mut();
            desk.sidebar.install(Some(&boot()), &SidebarAssets::default());
            desk.router.navigate_in_shell(list, Some("Selling".into()));
            desk.sidebar.project(app, &desk);
            let list_rows = app.get_desk_sidebar_rows();
            assert_eq!(list_rows.row_count(), 1);
            assert!(list_rows.row_data(0).unwrap().active);

            desk.router.navigate(Route::Form {
                doctype: "Sales Invoice".into(),
                name: "INV-1".into(),
            });
            desk.sidebar.project(app, &desk);
            assert!(std::ptr::eq(
                list_rows.as_any(),
                app.get_desk_sidebar_rows().as_any()
            ));

            desk.router.navigate(Route::Home { workspace: "Accounting".into() });
            desk.sidebar.project(app, &desk);
            let workspace_rows = app.get_desk_sidebar_rows();
            assert!(!std::ptr::eq(list_rows.as_any(), workspace_rows.as_any()));
            assert_eq!(workspace_rows.row_data(0).unwrap().label.as_str(), "Home");
        });
    }

    #[test]
    fn doctype_dashboard_resolves_through_doctype_shell_and_named_dashboard_stays_distinct() {
        let mut boot = boot();
        boot["canonical_shell"]["DocType"]["Item"] = json!("Stock");
        boot["canonical_shell"]["Dashboard"] = json!({"Stock": "Stock"});
        boot["module_sidebars"]["Stock"] = json!({
            "app": "erpnext",
            "label": "Stock",
            "workspaces": ["Stock"],
            "items": [
                {"type": "Link", "label": "Dashboard", "link_type": "Dashboard", "link_to": "Stock"},
                {"type": "Link", "label": "Item", "link_type": "DocType", "link_to": "Item"}
            ]
        });
        let data = SidebarBoot::from_boot(&boot).unwrap();
        let sidebar = DeskSidebar::default();
        let stock = &data.modules["Stock"];

        let doctype_dashboard = Route::Dashboard { doctype: "Item".into() };
        assert_eq!(data.shell_for_route(&doctype_dashboard, "", None), Some("Stock"));
        let rows = sidebar.rows(&data, "Stock", stock, route_entity(&doctype_dashboard));
        assert!(!rows[0].active);
        assert!(rows[1].active);

        let named_dashboard = Route::NamedDashboard { name: "Stock".into() };
        assert_eq!(data.shell_for_route(&named_dashboard, "", None), Some("Stock"));
        let rows = sidebar.rows(&data, "Stock", stock, route_entity(&named_dashboard));
        assert!(rows[0].active);
        assert!(!rows[1].active);
    }

    #[test]
    fn clicking_sidebar_dashboard_link_opens_named_dashboard_instead_of_doctype_dashboard() {
        use super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};

        run_ui(|events| {
            let server = DeskServer::new(|request| match request.route.as_str() {
                "POST /api/method/frappe.desk.doctype.dashboard.dashboard.get_permitted_cards" => {
                    DeskReply::json(json!({"message": [{"card": "Annual Sales"}]}))
                }
                "POST /api/method/frappe.desk.doctype.dashboard.dashboard.get_permitted_charts" => {
                    DeskReply::json(json!({"message": []}))
                }
                route if route.starts_with("GET /api/method/frappe.desk.reportview.get_list")
                    && route.contains("Number") =>
                {
                    DeskReply::json(json!({"message": [{
                        "name": "Annual Sales",
                        "label": "Annual Sales",
                        "document_type": "Sales Invoice",
                        "function": "Count",
                        "filters_json": "[]"
                    }]}))
                }
                "POST /api/method/frappe.desk.doctype.number_card.number_card.get_result" => {
                    DeskReply::json(json!({"message": 42}))
                }
                _ => DeskReply::json(json!({"message": {}})),
            });
            let fixture = DeskFixture::signed_in(
                &server.url,
                Route::Home { workspace: "Selling".into() },
            );
            let app = &fixture.app;
            let mut boot = boot();
            boot["canonical_shell"]["Dashboard"] = json!({"Selling": "Selling"});
            boot["module_sidebars"]["Selling"]["items"] = json!([
                {"type": "Link", "label": "Dashboard", "link_type": "Dashboard", "link_to": "Selling"},
                {"type": "Link", "label": "Sales Invoice", "link_type": "DocType", "link_to": "Sales Invoice"}
            ]);
            {
                let mut desk = fixture.desk.borrow_mut();
                desk.sidebar.install(Some(&boot), &SidebarAssets::default());
                desk.sidebar.project(app, &desk);
            }
            app.invoke_desk_sidebar_row_selected(0, false);
            events.until("named dashboard loaded", || {
                !fixture.desk.borrow().views.dashboard.loading
                    && fixture.desk.borrow().views.dashboard.number_cards.len() == 1
            });
            let desk = fixture.desk.borrow();
            assert_eq!(
                desk.router.current(),
                &Route::NamedDashboard { name: "Selling".into() }
            );
            assert!(desk.views.dashboard.named_dashboard);
            assert_eq!(desk.views.dashboard.dashboard_name, "Selling");
            assert_eq!(desk.views.dashboard.number_cards[0].label, "Annual Sales");
            assert_eq!(desk.views.dashboard.number_cards[0].value, "42");
            assert!(app.get_dashboard_is_named());
            assert_eq!(app.get_dashboard_title(), "Selling Dashboard");
            let requests = server.requests.lock().unwrap();
            assert!(requests.iter().any(|req| {
                req.route.ends_with(".get_permitted_cards")
                    && serde_json::from_str::<Value>(&req.body).ok().as_ref()
                        == Some(&json!({"dashboard_name": "Selling"}))
            }));
            assert!(requests.iter().all(|req| !req.route.contains("document_type%22%3A%22Selling")));
        });
    }
}
