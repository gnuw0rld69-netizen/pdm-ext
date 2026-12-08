//! The one core page for extensions. It does not render extension widgets itself: a page, when the
//! extension has one, is loaded in an iframe from the `/ext/{id}/ui` seam.

use serde::Deserialize;

use pwt::css::FlexFit;
use pwt::prelude::*;
use pwt::widget::{Button, Column, Container, Panel, Row};

use proxmox_yew_comp::http_get;

#[derive(Clone, PartialEq, Deserialize)]
struct ExtensionInfo {
    id: String,
    name: String,
    version: String,
    enabled: bool,
    access: String,
    ui: bool,
    compatible: bool,
    running: bool,
    source: String,
    #[serde(default)]
    error: Option<String>,
}

#[function_component(ExtensionsPanel)]
pub fn extensions_panel() -> Html {
    let items = use_state(Vec::<ExtensionInfo>::new);
    let load_error = use_state(|| None::<String>);
    let selected = use_state(|| None::<String>);
    let reload = use_state(|| 0u32);

    {
        let items = items.clone();
        let load_error = load_error.clone();
        use_effect_with(*reload, move |_| {
            wasm_bindgen_futures::spawn_local(async move {
                let loaded: Result<Vec<ExtensionInfo>, _> = http_get("/ext", None).await;
                match loaded {
                    Ok(list) => {
                        load_error.set(None);
                        items.set(list);
                    }
                    Err(err) => load_error.set(Some(crate::error_text(&err))),
                }
            });
            || ()
        });
    }

    let mut column = Column::new().class(FlexFit).gap(2).padding(2);
    column.add_child(
        Row::new()
            .gap(2)
            .class("pwt-align-items-center")
            .with_child(html! { <span>{tr!("Extensions")}</span> })
            .with_child(Button::new(tr!("Reload")).on_activate({
                let reload = reload.clone();
                move |_| reload.set(*reload + 1)
            })),
    );
    column.add_child(html! {
        <div class="pwt-font-size-small">{tr!("Enable or disable an extension with the root tool pdm-ext. This page does not change the core configuration.")}</div>
    });
    if let Some(err) = &*load_error {
        column.add_child(html! { <div class="pwt-color-error">{err}</div> });
    }
    if items.is_empty() && load_error.is_none() {
        column.add_child(html! { <div>{tr!("No extensions")}</div> });
    }
    for ext in items.iter() {
        let id = ext.id.clone();
        let label = format!(
            "{} {} — {}{}",
            ext.name,
            ext.version,
            state_label(ext),
            ext.error
                .as_ref()
                .map(|err| format!(" ({err})"))
                .unwrap_or_default()
        );
        let selected_id = selected.clone();
        column.add_child(
            Button::new(label).on_activate(move |_| {
                selected_id.set(Some(id.clone()));
            }),
        );
    }
    if let Some(id) = selected.as_ref() {
        if let Some(ext) = items.iter().find(|ext| &ext.id == id) {
            column.add_child(detail(ext));
        }
    }

    Panel::new()
        .class(FlexFit)
        .title(tr!("Extensions"))
        .with_child(Container::new().class(FlexFit).with_child(column))
        .into()
}

fn state_label(ext: &ExtensionInfo) -> String {
    let label = if ext.error.is_some() || !ext.compatible {
        tr!("Not usable")
    } else if !ext.enabled {
        tr!("Disabled")
    } else if ext.running {
        tr!("Running")
    } else {
        tr!("Enabled")
    };
    label.to_string()
}

fn detail(ext: &ExtensionInfo) -> Html {
    let mut column = Column::new().class(FlexFit).gap(1);
    column.add_child(html! {
        <div class="pwt-font-size-small">
            {format!(
                "{} · {} · {} · {}",
                ext.id, ext.access, ext.source, state_label(ext)
            )}
        </div>
    });
    if ext.ui && ext.enabled && ext.compatible && ext.error.is_none() {
        let src = format!("/api2/json/ext/{}/ui", ext.id);
        column.add_child(html! {
            <iframe
                title={ext.name.clone()}
                src={src}
                style="flex:1;width:100%;min-height:24rem;border:1px solid var(--pwt-color-border, #ccc);background:#fff"
            />
        });
    } else if !ext.ui {
        column.add_child(html! { <div>{tr!("This extension has no page.")}</div> });
    }
    column.into()
}
