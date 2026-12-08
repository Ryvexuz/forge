//! Panel provider trait, panel status, and in-process `catch_unwind` panic containment.

use crate::dock::{PanelId, Rect};
use crate::protocol::{DrawCmd, DrawList, PanelInputMsg, PanelOutputMsg};
use crate::services::CoreAccess;
use std::panic::{self, AssertUnwindSafe};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelStatus {
    Active,
    Dormant { kind: String },
    Failed { owner: String, reason: String },
}

pub trait PanelProvider {
    fn kind(&self) -> &str;
    fn on_input(&mut self, panel_id: PanelId, msg: &PanelInputMsg) -> Vec<PanelOutputMsg>;
    fn draw(
        &mut self,
        panel_id: PanelId,
        core: &dyn CoreAccess,
        rect: Rect,
    ) -> Result<DrawList, String>;
    fn state(&self, panel_id: PanelId) -> Vec<u8>;
    fn restore_state(&mut self, panel_id: PanelId, bytes: &[u8]);
}

pub struct RegisteredProvider {
    pub owner: String,
    pub disabled_reason: Option<String>,
    pub provider: Box<dyn PanelProvider>,
}

impl RegisteredProvider {
    pub fn new(owner: impl Into<String>, provider: Box<dyn PanelProvider>) -> Self {
        Self {
            owner: owner.into(),
            disabled_reason: None,
            provider,
        }
    }

    pub fn is_disabled(&self) -> bool {
        self.disabled_reason.is_some()
    }

    pub fn safe_draw(
        &mut self,
        panel_id: PanelId,
        core: &dyn CoreAccess,
        rect: Rect,
    ) -> Result<DrawList, String> {
        if let Some(reason) = &self.disabled_reason {
            return Err(reason.clone());
        }
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            self.provider.draw(panel_id, core, rect)
        }));
        match result {
            Ok(Ok(dl)) => Ok(dl),
            Ok(Err(e)) => {
                self.disabled_reason = Some(e.clone());
                Err(e)
            }
            Err(payload) => {
                let msg = panic_payload_to_string(&payload);
                let reason = format!("panic in {}::draw: {msg}", self.owner);
                self.disabled_reason = Some(reason.clone());
                Err(reason)
            }
        }
    }

    pub fn safe_on_input(
        &mut self,
        panel_id: PanelId,
        msg: &PanelInputMsg,
    ) -> Result<Vec<PanelOutputMsg>, String> {
        if let Some(reason) = &self.disabled_reason {
            return Err(reason.clone());
        }
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            self.provider.on_input(panel_id, msg)
        }));
        match result {
            Ok(outputs) => Ok(outputs),
            Err(payload) => {
                let text = panic_payload_to_string(&payload);
                let reason = format!("panic in {}::on_input: {text}", self.owner);
                self.disabled_reason = Some(reason.clone());
                Err(reason)
            }
        }
    }
}

pub fn placeholder_draw_list(rect: Rect, bg_rgba: u32, text_rgba: u32, label: &str) -> DrawList {
    let mut commands = Vec::with_capacity(2);
    commands.push(DrawCmd::Rect {
        x: rect.x,
        y: rect.y,
        w: rect.w,
        h: rect.h,
        rgba: bg_rgba,
    });
    if rect.w > 12 && rect.h > 20 {
        commands.push(DrawCmd::Glyphs {
            x: rect.x + 6,
            y: rect.y + 4,
            rgba: text_rgba,
            cells: label.as_bytes().to_vec(),
        });
    }
    DrawList { commands }
}

fn panic_payload_to_string(payload: &Box<dyn core::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}
