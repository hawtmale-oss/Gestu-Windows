use super::{SettingsInputs, components::*, search::card_ids};
use crate::hugging_face::{self as hf, Model};
use crate::icons::IconName;
use crate::state::{AppController, UiNotification};
use crate::theme::{GestuPalette, argb_to_hsla};
use crate::turn_runtime::{read_recover, write_recover};
use gpui_kit::component::input::Input;
use gpui_kit::{Div, ParentElement, Styled, div, prelude::FluentBuilder as _, px};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

#[derive(Default, Clone)]
struct View {
    files: Vec<Model>,
    busy: bool,
    status: String,
    fraction: Option<f32>,
}
#[derive(Default)]
pub(super) struct Downloads {
    view: RwLock<View>,
    cancel: AtomicBool,
}

enum Action {
    Find(String),
    Download(Model, bool),
}

impl Downloads {
    fn begin(self: &Arc<Self>, ctrl: &Arc<AppController>, action: Action) {
        let mut v = write_recover(&self.view);
        if v.busy {
            return;
        }
        let cached = matches!(&action, Action::Download(m, _) if m.path(&ctrl.local_llama.config().effective_models_dir()).is_file());
        if !cached && ctrl.settings.total_privacy_mode() {
            v.status =
                "Total Privacy blocks Hugging Face downloads. You can still browse local files."
                    .into();
            return;
        }
        v.status = match &action {
            Action::Find(_) => {
                v.files.clear();
                "Finding available GGUF files…".into()
            }
            Action::Download(m, _) => format!("Preparing {}…", m.file),
        };
        v.busy = true;
        v.fraction = None;
        drop(v);
        self.cancel.store(false, Ordering::Release);
        let ui = self.clone();
        let c = ctrl.clone();
        let old_voice = c.settings.local_voice_model();
        let generation = c.selection_generation();
        ctrl.runtime.spawn(async move {
            let run = async {
                let client = hf::client()?;
                match action {
                    Action::Find(raw) => {
                        let files = hf::list(&client, &raw).await?;
                        let status = format!("{} files in {}", files.len(), files[0].repo);
                        write_recover(&ui.view).files = files;
                        Ok::<_, String>(status)
                    }
                    Action::Download(m, for_voice) => {
                        let dir = c.local_llama.config().effective_models_dir();
                        let path = m
                            .download(&client, &dir, !cached, |received| {
                                let mut view = write_recover(&ui.view);
                                view.fraction = Some(received as f32 / m.size as f32);
                                view.status = format!(
                                    "{} {} · {} of {}",
                                    if cached {"Verifying"} else {"Downloading"},
                                    m.file,
                                    format_bytes(received),
                                    format_bytes(m.size)
                                );
                                let _ = c.ui_tx.send(UiNotification::Refresh);
                            })
                            .await?;
                        crate::model_picker::invalidate_model_scan();
                        if for_voice
                            && generation == c.selection_generation()
                            && c.settings.local_voice_model() == old_voice
                            && !ui.cancel.load(Ordering::Acquire)
                            && (cached || !c.settings.total_privacy_mode())
                        {
                            c.select_voice_model(Some(path));
                            Ok(format!("Verified {} and selected it for voice.", m.file))
                        } else {
                            Ok(format!(
                                "Verified {}. Choose it in Local Models or Voice agent model.",
                                m.file
                            ))
                        }
                    }
                }
            };
            let cancelled = async {
                while !ui.cancel.load(Ordering::Acquire) && (cached || !c.settings.total_privacy_mode()) {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            };
            let result = tokio::select! {
                biased;
                _=cancelled=>"Cancelled.".to_owned(),
                res=run=>res.unwrap_or_else(|s|s)
            };
            let mut view = write_recover(&ui.view);
            view.status = result;
            view.busy = false;
            view.fraction = None;
            let _ = c.ui_tx.send(UiNotification::Refresh);
        });
    }
}

pub(super) fn card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let hub = &inputs.hub;
    let v = read_recover(&hub.view).clone();
    let recommended = hf::recommended();
    let ready = recommended
        .path(&ctrl.local_llama.config().effective_models_dir())
        .is_file();
    let c = ctrl.clone();
    let start = hub.clone();
    let c2 = ctrl.clone();
    let search = hub.clone();
    let query = inputs.hub_query.clone();
    let stop = hub.clone();
    settings_card_with(
        palette,
        inputs.is_highlighted(card_ids::LOCAL_HUB),
        |card| {
            card.gap(px(10.0))
            .child(card_header(IconName::Download,"Download from Hugging Face",Some(
                "For quick voice replies, try Qwen 3.5 2B with 32K context. Your chat model stays the same."),palette))
            .when(!v.busy,|card|card
                .child(div().flex().flex_wrap().items_center().gap(px(8.0))
                  .child(action_pill_icon("hf-quick-voice",Some(IconName::AudioLines),
                    if ready {"Use Qwen 3.5 2B for voice"}else{"Download and use for voice"},true,false,palette,move |_,cx|{
                        start.begin(&c,Action::Download(hf::recommended(),true));
                        cx.refresh_windows();
                    }))
                  .child(field_label(&format!("Unsloth · Q4_K_M · {}",format_bytes(recommended.size)),palette)))
                .child(div().flex().flex_wrap().items_center().gap(px(8.0))
                  .child(div().flex_1().min_w(px(180.0)).child(themed_input_box(palette,Input::new(&inputs.hub_query))))
                  .child(action_pill_icon("hf-search",None,"Find GGUF files",false,false,palette,move |_,cx|{
                      search.begin(&c2,Action::Find(query.read(cx).value().trim().to_string()));
                      cx.refresh_windows();
                  }))))
            .when(v.busy,|card|card.child(div().flex().child(action_pill_icon("hf-cancel",None,"Cancel",false,false,palette,move |_,_|{
                stop.cancel.store(true,Ordering::Release);
            }))))
            .when_some(v.fraction,|card,frac|card.child(div().w_full().h(px(4.)).bg(argb_to_hsla(palette.surface_container))
              .child(div().h_full().w(gpui_kit::relative(frac.clamp(0.,1.))).bg(argb_to_hsla(palette.primary)))))
            .when(!v.status.is_empty(),|card|card.child(field_label(&v.status,palette)))
            .when(!v.busy,|card|card.children(v.files.into_iter().enumerate().map(|(i,m)|{
                let c=ctrl.clone();
                let download=hub.clone();
                div().flex().items_center().gap(px(8.)).min_w_0()
                    .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(argb_to_hsla(palette.on_background)).child(m.file.clone()))
                    .child(action_pill_icon(format!("hf-model-{i}"),Some(IconName::Download),format_bytes(m.size),false,false,palette,move |_,cx|{
                        download.begin(&c,Action::Download(m.clone(),false));
                        cx.refresh_windows();
                    }))
            })))
        },
    )
}
