//! Mode descriptors, lazy first-select activation, unified registration, and workspace state.

use crate::layout_file::Layout;
use crate::panel::RegisteredProvider;
use crate::protocol::{ProtocolMsg, Registration};
use crate::theme::Theme;
use core::fmt;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeDescriptor {
    pub id: String,
    pub name: String,
    pub group: String,
    pub panel_kinds: Vec<String>,
    pub tool_ids: Vec<String>,
}

impl From<Registration> for ModeDescriptor {
    fn from(reg: Registration) -> Self {
        Self {
            id: reg.mode_id,
            name: reg.mode_name,
            group: reg.group,
            panel_kinds: reg.panel_kinds,
            tool_ids: reg.tool_ids,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    IdOwned { id: String, existing_owner: String },
    UnknownMode(String),
    ExpectedRegistrationMessage,
    InvalidId(String),
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IdOwned { id, existing_owner } => {
                write!(f, "id_owned: '{id}' is already owned by '{existing_owner}'")
            }
            Self::UnknownMode(m) => write!(f, "unknown mode '{m}'"),
            Self::ExpectedRegistrationMessage => write!(f, "expected Register protocol message"),
            Self::InvalidId(id) => write!(f, "invalid registration id '{id}'"),
        }
    }
}

impl std::error::Error for RegistryError {}

pub type ActivatorFn = Box<dyn FnMut()>;

struct ModeEntry {
    owner: String,
    descriptor: ModeDescriptor,
    activated: bool,
    activation_count: u32,
    activator: Option<ActivatorFn>,
}

/// Registry for both first-party crate groups and out-of-process plugins via [`ProtocolMsg::Register`].
#[derive(Default)]
pub struct ModeRegistry {
    modes: HashMap<String, ModeEntry>,
    mode_order: Vec<String>,
    panel_owners: HashMap<String, String>,
    tool_owners: HashMap<String, String>,
    active_mode: Option<String>,
}

impl ModeRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_via_message(
        &mut self,
        owner: impl Into<String>,
        msg: &ProtocolMsg,
        activator: Option<ActivatorFn>,
    ) -> Result<(), RegistryError> {
        let ProtocolMsg::Register(reg) = msg else {
            return Err(RegistryError::ExpectedRegistrationMessage);
        };
        let owner = owner.into();
        if reg.mode_id.is_empty() || reg.group.is_empty() {
            return Err(RegistryError::InvalidId(reg.mode_id.clone()));
        }
        if let Some(existing) = self.modes.get(&reg.mode_id) {
            return Err(RegistryError::IdOwned {
                id: reg.mode_id.clone(),
                existing_owner: existing.owner.clone(),
            });
        }
        for kind in &reg.panel_kinds {
            if kind.is_empty() {
                return Err(RegistryError::InvalidId(kind.clone()));
            }
            if let Some(existing_owner) = self.panel_owners.get(kind) {
                return Err(RegistryError::IdOwned {
                    id: kind.clone(),
                    existing_owner: existing_owner.clone(),
                });
            }
        }
        for tool in &reg.tool_ids {
            if tool.is_empty() {
                return Err(RegistryError::InvalidId(tool.clone()));
            }
            if let Some(existing_owner) = self.tool_owners.get(tool) {
                return Err(RegistryError::IdOwned {
                    id: tool.clone(),
                    existing_owner: existing_owner.clone(),
                });
            }
        }

        for kind in &reg.panel_kinds {
            self.panel_owners.insert(kind.clone(), owner.clone());
        }
        for tool in &reg.tool_ids {
            self.tool_owners.insert(tool.clone(), owner.clone());
        }
        let mode_id = reg.mode_id.clone();
        self.mode_order.push(mode_id.clone());
        self.modes.insert(
            mode_id,
            ModeEntry {
                owner,
                descriptor: ModeDescriptor::from(reg.clone()),
                activated: false,
                activation_count: 0,
                activator,
            },
        );
        Ok(())
    }

    pub fn register(
        &mut self,
        owner: impl Into<String>,
        descriptor: ModeDescriptor,
        activator: Option<ActivatorFn>,
    ) -> Result<(), RegistryError> {
        let msg = ProtocolMsg::Register(Registration {
            mode_id: descriptor.id,
            mode_name: descriptor.name,
            group: descriptor.group,
            panel_kinds: descriptor.panel_kinds,
            tool_ids: descriptor.tool_ids,
        });
        self.register_via_message(owner, &msg, activator)
    }

    /// Select `mode_id`, lazily activating its group on first selection only. Makes zero core calls.
    pub fn select(&mut self, mode_id: &str) -> Result<&ModeDescriptor, RegistryError> {
        let entry = self
            .modes
            .get_mut(mode_id)
            .ok_or_else(|| RegistryError::UnknownMode(mode_id.to_string()))?;
        if !entry.activated {
            entry.activated = true;
            entry.activation_count += 1;
            if let Some(act) = entry.activator.as_mut() {
                act();
            }
        }
        self.active_mode = Some(mode_id.to_string());
        Ok(&self.modes[mode_id].descriptor)
    }

    pub fn active_mode(&self) -> Option<&str> {
        self.active_mode.as_deref()
    }

    pub fn active_descriptor(&self) -> Option<&ModeDescriptor> {
        self.active_mode
            .as_deref()
            .and_then(|id| self.modes.get(id))
            .map(|e| &e.descriptor)
    }

    pub fn activation_count(&self, mode_id: &str) -> u32 {
        self.modes
            .get(mode_id)
            .map(|e| e.activation_count)
            .unwrap_or(0)
    }

    pub fn is_activated(&self, mode_id: &str) -> bool {
        self.modes.get(mode_id).is_some_and(|e| e.activated)
    }

    pub fn descriptor(&self, mode_id: &str) -> Option<&ModeDescriptor> {
        self.modes.get(mode_id).map(|e| &e.descriptor)
    }

    pub fn panel_owner(&self, kind: &str) -> Option<&str> {
        self.panel_owners.get(kind).map(String::as_str)
    }

    pub fn mode_ids(&self) -> &[String] {
        &self.mode_order
    }
}

/// Shell workspace state combining mode registry, per-mode dock perspectives, providers, and theme.
pub struct Workspace {
    pub registry: ModeRegistry,
    pub layout: Layout,
    pub theme: Theme,
    pub providers: HashMap<String, RegisteredProvider>,
}

impl Workspace {
    pub fn new(layout: Layout, theme: Theme) -> Self {
        Self {
            registry: ModeRegistry::new(),
            layout,
            theme,
            providers: HashMap::new(),
        }
    }

    pub fn register_provider(&mut self, provider: RegisteredProvider) {
        let kind = provider.provider.kind().to_string();
        self.providers.insert(kind, provider);
    }

    /// Switch mode perspective and active tool set without touching or copying core data.
    pub fn switch_mode(&mut self, mode_id: &str) -> Result<&ModeDescriptor, RegistryError> {
        let desc = self.registry.select(mode_id)?;
        if self.layout.perspective(mode_id).is_some() {
            self.layout.active_mode = mode_id.to_string();
        }
        Ok(desc)
    }
}
