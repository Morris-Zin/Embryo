use super::*;
use crate::frappe_views::PrintPreviewState;

pub(super) fn load_startup_warning(
    app: &AppWindow,
    state: &PilotState,
    desk: &mut FullDeskControllers,
) {
    if desk.views.startup_warning_checked {
        return;
    }
    let Some(client) = state.erp_client.clone() else { return };
    let context = crate::frappe_views::dashboard::DynamicContext::from_boot(
        state.frappe_boot.as_ref().unwrap_or(&serde_json::Value::Null), String::new(),
    );
    let generation = desk.view_generation.clone();
    let token = generation.current();
    desk.views.startup_warning_checked = true;
    let app = app.as_weak();
    crate::runtime::spawn_erp_background(
        app,
        move || crate::frappe_views::dashboard::startup_filter_error(&client, &context),
        move |app, warning| with_desk_state(|_, desk| {
            if generation.is_current(token) {
                if let Some(warning) = warning {
                    app.set_view_error_message(warning.clone().into());
                    desk.views.error_dialog = warning;
                }
            }
        }),
    );
}

pub(super) fn prepare(
    state: &PilotState,
    desk: &mut FullDeskControllers,
    doctype: &str,
    name: &str,
    format: &str,
) {
    let mut preview = PrintPreviewState::new(doctype, name);
    preview.active_print_format = format.to_owned();
    if let Some(boot) = state.frappe_boot.as_ref() {
        if let Some(language) = boot["lang"].as_str() {
            preview.user_language = language.to_owned();
        }
        preview.set_boot_print_settings(boot);
    }
    desk.views.print_preview = preview;
}

pub(super) fn sync(app: &AppWindow, desk: &FullDeskControllers) {
    if !matches!(desk.router.current(), Route::Print { .. }) {
        return;
    }
    let preview = &desk.views.print_preview;
    if let Some((_, breadcrumb)) = preview.breadcrumb.split_once(" / ") {
        app.set_shell_breadcrumb(breadcrumb.into());
    }
    app.set_print_title(preview.breadcrumb.as_str().into());
    app.set_print_breadcrumb_prefix(preview.breadcrumb.strip_suffix("Print").unwrap_or_default().into());
    app.set_print_formats(slint_model(
        preview
            .print_formats
            .iter()
            .map(|f| f.name.as_str().into())
            .collect(),
    ));
    app.set_print_active_format(preview.active_print_format.as_str().into());
    app.set_print_paper_size(preview.paper_size.as_str().into());
    app.set_print_orientation(preview.orientation.as_str().into());
    app.set_print_show_item_options(preview.show_item_options);
    app.set_print_compact_items(preview.compact_items.unwrap_or_default());
    app.set_print_uom_after_quantity(preview.uom_after_quantity.unwrap_or_default());
    app.set_print_show_zero_taxes(preview.show_zero_taxes.unwrap_or_default());
    app.set_print_font(preview.print_font.as_str().into());
    app.set_print_letterheads(slint_model(
        preview
            .letterheads
            .iter()
            .map(|lh| lh.name.as_str().into())
            .collect(),
    ));
    app.set_print_active_letterhead(preview.active_letterhead.as_str().into());
    let languages: Vec<SharedString> = preview
        .languages
        .iter()
        .map(|language| {
            if language.description.is_empty() {
                language.value.as_str().into()
            } else {
                language.description.as_str().into()
            }
        })
        .collect();
    let selected = preview
        .languages
        .iter()
        .position(|language| language.value == preview.language);
    app.set_print_active_language(selected.map(|i| languages[i].clone()).unwrap_or_default());
    app.set_print_languages(slint_model(languages));
    app.set_print_status_message(preview.status_message.as_str().into());
    app.set_print_status_is_error(preview.status_is_error);
    app.set_print_loading(preview.loading);
    app.set_print_has_pdf(preview.has_pdf());
    app.set_print_page_index(preview.page_index as i32);
    app.set_print_page_count(preview.page_count as i32);
    app.set_print_zoom(i32::from(preview.zoom));
    let page = preview
        .page
        .clone()
        .map(slint::Image::from_rgba8)
        .unwrap_or_default();
    app.set_print_page_image(page);
}

fn update_preview(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    job: impl FnOnce(&mut PrintPreviewState, &ErpClient) + Send + 'static,
) {
    if desk.views.print_preview.loading || !matches!(desk.router.current(), Route::Print { .. }) {
        return;
    }
    queue_view_work(app, state, desk, move |views, client| {
        job(&mut views.print_preview, client)
    });
}

pub(super) fn bind(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    let context = {
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || (app.unwrap(), state.clone(), desk.clone())
    };
    app.on_print_preview_close_clicked({
        let context = context.clone();
        move || {
            let (app, state, desk) = context();
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            let preview = &desk.views.print_preview;
            let route = Route::Form { doctype: preview.doctype.clone(), name: preview.document_name.clone() };
            if desk.router.previous() != Some(&route)
                || !navigate_router_history(&app, &mut state, &mut desk, false)
            {
                navigate_and_load(&app, &mut state, &mut desk, route);
            }
        }
    });
    app.on_print_settings_clicked({
        let context = context.clone();
        move || {
            let (app, state, desk) = context();
            dispatch_navigation_target(
                &app,
                &mut state.borrow_mut(),
                &mut desk.borrow_mut(),
                WorkspaceNavigationTarget::DocumentForm {
                    doctype: "Print Settings".to_owned(),
                    name: "Print Settings".to_owned(),
                },
            );
        }
    });

    let update = {
        let context = context.clone();
        move |job: fn(&mut PrintPreviewState, &ErpClient)| {
            let (app, state, desk) = context();
            update_preview(&app, &mut state.borrow_mut(), &mut desk.borrow_mut(), job);
        }
    };
    app.on_print_refresh_clicked({
        let update = update.clone();
        move || {
            update(|preview, client| {
                let _ = preview.refresh_preview(client);
            })
        }
    });
    app.on_print_save_pdf_clicked({
        let update = update.clone();
        move || {
            update(|preview, client| {
                let _ = preview.save_pdf_to(client, None);
            })
        }
    });
    app.on_print_to_printer_clicked({
        let update = update.clone();
        move || {
            update(|preview, client| {
                let _ = preview.print_to_windows_printer(client, None);
            })
        }
    });

    app.on_print_paper_size_selected({
        let context = context.clone();
        move |size| {
            let (app, state, desk) = context();
            update_preview(&app, &mut state.borrow_mut(), &mut desk.borrow_mut(), move |preview, client| {
                preview.paper_size = size.to_string();
                let _ = preview.refresh_preview(client);
            });
        }
    });
    app.on_print_font_selected({
        let context = context.clone();
        move |font| {
            let (app, state, desk) = context();
            update_preview(&app, &mut state.borrow_mut(), &mut desk.borrow_mut(), move |preview, client| {
                preview.print_font = font.to_string();
                let _ = preview.refresh_preview(client);
            });
        }
    });
    app.on_print_orientation_selected({
        let context = context.clone();
        move |orientation| {
            let (app, state, desk) = context();
            update_preview(&app, &mut state.borrow_mut(), &mut desk.borrow_mut(), move |preview, client| {
                preview.orientation = orientation.to_string();
                let _ = preview.refresh_preview(client);
            });
        }
    });
    app.on_print_option_toggled({
        let context = context.clone();
        move |option, checked| {
            let (app, state, desk) = context();
            update_preview(&app, &mut state.borrow_mut(), &mut desk.borrow_mut(), move |preview, client| {
                match option.as_str() {
                    "compact_item_print" => preview.compact_items = Some(checked),
                    "print_uom_after_quantity" => preview.uom_after_quantity = Some(checked),
                    "print_taxes_with_zero_amount" => preview.show_zero_taxes = Some(checked),
                    _ => return,
                }
                let _ = preview.refresh_preview(client);
            });
        }
    });
    app.on_print_format_changed({
        let context = context.clone();
        move |format| {
            let (app, state, desk) = context();
            update_preview(
                &app,
                &mut state.borrow_mut(),
                &mut desk.borrow_mut(),
                move |preview, client| {
                    let _ = preview.select_format(format.to_string(), client);
                },
            );
        }
    });
    app.on_print_letterhead_selected({
        let context = context.clone();
        move |letterhead| {
            let (app, state, desk) = context();
            update_preview(
                &app,
                &mut state.borrow_mut(),
                &mut desk.borrow_mut(),
                move |preview, client| {
                    preview.active_letterhead = letterhead.to_string();
                    let _ = preview.refresh_preview(client);
                },
            );
        }
    });
    app.on_print_language_selected({
        let context = context.clone();
        move |index| {
            let (app, state, desk) = context();
            update_preview(
                &app,
                &mut state.borrow_mut(),
                &mut desk.borrow_mut(),
                move |preview, client| {
                    if let Some(language) = preview.languages.get(index as usize) {
                        preview.language = language.value.clone();
                        let _ = preview.refresh_preview(client);
                    }
                },
            );
        }
    });
    app.on_print_page_changed({
        let context = context.clone();
        move |delta| {
            let (app, state, desk) = context();
            update_preview(
                &app,
                &mut state.borrow_mut(),
                &mut desk.borrow_mut(),
                move |preview, _| {
                    if let Some(index) = preview.page_index.checked_add_signed(delta as isize) {
                        if index < preview.page_count {
                            let _ = preview.show_page(index, preview.zoom);
                        }
                    }
                },
            );
        }
    });
    app.on_print_zoom_changed(move |zoom| {
        let (app, state, desk) = context();
        update_preview(
            &app,
            &mut state.borrow_mut(),
            &mut desk.borrow_mut(),
            move |preview, _| {
                let zoom = u16::try_from(zoom).unwrap_or(preview.zoom);
                if zoom != preview.zoom {
                    let _ = preview.show_page(preview.page_index, zoom);
                }
            },
        );
    });
}
