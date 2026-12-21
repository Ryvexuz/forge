//! Deterministic provider registry, health probing, fallback routing, and job tracking.

use std::collections::BTreeMap;

use super::provider::{AssetGenProvider, OFFLINE_PROVIDER_ID, OfflineFallbackProvider};
use super::types::{
    AssetGenError, AssetGenHealth, AssetGenHealthState, AssetGenJobId, AssetGenJobStatus,
    AssetGenOperation, AssetGenProviderInfo, AssetGenResponse, EditImageRequest,
    GenerateImageRequest, ImageTo3dRequest, RemoveBgRequest,
};

/// Routing policy applied when the active provider is missing, offline, incapable,
/// or fails with a fallback-eligible error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FallbackPolicy {
    Strict,
    #[default]
    FallbackToOffline,
    FallbackToFirstHealthy,
}

/// Registry owning asset-generation providers, active selection, fallback policy,
/// and per-job provider routing.
pub struct AssetGenRegistry {
    providers: BTreeMap<String, Box<dyn AssetGenProvider>>,
    offline_provider: OfflineFallbackProvider,
    active_provider_id: Option<String>,
    fallback_policy: FallbackPolicy,
    job_routes: BTreeMap<AssetGenJobId, String>,
}

enum PrimaryAttempt {
    Dispatched(Result<AssetGenResponse, AssetGenError>),
    Offline(String),
    Unsupported,
}

impl Default for AssetGenRegistry {
    fn default() -> Self {
        Self::with_offline_default()
    }
}

impl AssetGenRegistry {
    /// Creates an empty registry with no active provider and `FallbackToOffline` policy.
    pub fn new() -> Self {
        Self {
            providers: BTreeMap::new(),
            offline_provider: OfflineFallbackProvider::new(),
            active_provider_id: None,
            fallback_policy: FallbackPolicy::FallbackToOffline,
            job_routes: BTreeMap::new(),
        }
    }

    /// Creates a registry with [`OfflineFallbackProvider`] registered under `"offline"`
    /// and selected as the active provider.
    pub fn with_offline_default() -> Self {
        let mut registry = Self::new();
        registry.register(Box::new(OfflineFallbackProvider::new()));
        registry.active_provider_id = Some(OFFLINE_PROVIDER_ID.to_string());
        registry
    }

    /// Registers a provider keyed by `provider.info().id`, returning any previous provider
    /// registered under the same ID.
    pub fn register(
        &mut self,
        provider: Box<dyn AssetGenProvider>,
    ) -> Option<Box<dyn AssetGenProvider>> {
        let id = provider.info().id;
        self.providers.insert(id, provider)
    }

    /// Removes a provider by ID. Clears `active_provider_id` if the removed provider was active.
    pub fn unregister(&mut self, id: &str) -> Option<Box<dyn AssetGenProvider>> {
        if self.active_provider_id.as_deref() == Some(id) {
            self.active_provider_id = None;
        }
        self.providers.remove(id)
    }

    /// Sets the active provider to `id`, which must be registered or equal to
    /// [`OFFLINE_PROVIDER_ID`].
    pub fn set_active(&mut self, id: impl Into<String>) -> Result<(), AssetGenError> {
        let id = id.into();
        if self.providers.contains_key(&id) || id == OFFLINE_PROVIDER_ID {
            self.active_provider_id = Some(id);
            Ok(())
        } else {
            Err(AssetGenError::provider_not_found(id))
        }
    }

    /// Returns the currently active provider ID, if any.
    pub fn active_provider_id(&self) -> Option<&str> {
        self.active_provider_id.as_deref()
    }

    /// Updates the fallback routing policy.
    pub fn set_fallback_policy(&mut self, policy: FallbackPolicy) {
        self.fallback_policy = policy;
    }

    /// Returns the current fallback routing policy.
    pub fn fallback_policy(&self) -> FallbackPolicy {
        self.fallback_policy
    }

    /// Lists registered provider metadata in deterministic `BTreeMap` key order.
    pub fn list_providers(&self) -> Vec<AssetGenProviderInfo> {
        self.providers.values().map(|p| p.info()).collect()
    }

    /// Probes health of all registered providers in deterministic `BTreeMap` key order.
    pub fn probe_all_health(&self) -> Vec<AssetGenHealth> {
        self.providers.values().map(|p| p.health_check()).collect()
    }

    /// Probes health of the specified provider, or the active provider when `None`.
    pub fn health_check(&self, provider_id: Option<&str>) -> AssetGenHealth {
        let target_id = match provider_id {
            Some(id) => id,
            None => match self.active_provider_id.as_deref() {
                Some(id) => id,
                None => return self.offline_provider.health_check(),
            },
        };

        if let Some(provider) = self.providers.get(target_id) {
            provider.health_check()
        } else if target_id == OFFLINE_PROVIDER_ID {
            self.offline_provider.health_check()
        } else {
            AssetGenHealth {
                provider_id: target_id.to_string(),
                state: AssetGenHealthState::Offline,
                latency_ms: None,
                message: format!("provider '{target_id}' is not registered"),
                active_jobs: 0,
            }
        }
    }

    /// Returns the provider ID recorded as owning `job_id`, if any.
    pub fn job_provider(&self, job_id: &AssetGenJobId) -> Option<&str> {
        self.job_routes.get(job_id).map(String::as_str)
    }

    /// Validates and routes an image-generation request.
    pub fn generate_image(
        &mut self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        self.dispatch(AssetGenOperation::GenerateImage, |p| p.generate_image(req))
    }

    /// Validates and routes an image-editing request.
    pub fn edit_image(
        &mut self,
        req: &EditImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        self.dispatch(AssetGenOperation::EditImage, |p| p.edit_image(req))
    }

    /// Validates and routes an image-to-3D request.
    pub fn image_to_3d(
        &mut self,
        req: &ImageTo3dRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        self.dispatch(AssetGenOperation::ImageTo3d, |p| p.image_to_3d(req))
    }

    /// Validates and routes a background-removal request.
    pub fn remove_bg(&mut self, req: &RemoveBgRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        self.dispatch(AssetGenOperation::RemoveBg, |p| p.remove_bg(req))
    }

    /// Queries job status from the provider that originally accepted `job_id`.
    pub fn job_status(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        let Some(owner_id) = self.job_routes.get(job_id) else {
            return Err(AssetGenError::job_not_found(None::<&str>, job_id));
        };
        if let Some(provider) = self.providers.get(owner_id) {
            provider.job_status(job_id)
        } else if owner_id == OFFLINE_PROVIDER_ID {
            self.offline_provider.job_status(job_id)
        } else {
            Err(AssetGenError::provider_not_found(owner_id.clone()))
        }
    }

    /// Requests cancellation from the provider that originally accepted `job_id`.
    pub fn cancel_job(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        let Some(owner_id) = self.job_routes.get(job_id) else {
            return Err(AssetGenError::job_not_found(None::<&str>, job_id));
        };
        if let Some(provider) = self.providers.get(owner_id) {
            provider.cancel_job(job_id)
        } else if owner_id == OFFLINE_PROVIDER_ID {
            self.offline_provider.cancel_job(job_id)
        } else {
            Err(AssetGenError::provider_not_found(owner_id.clone()))
        }
    }

    fn record_route(&mut self, resp: &AssetGenResponse) {
        self.job_routes
            .insert(resp.job_id.clone(), resp.provider_id.clone());
    }

    fn dispatch_offline<F>(&mut self, invoke: &F) -> Result<AssetGenResponse, AssetGenError>
    where
        F: Fn(&dyn AssetGenProvider) -> Result<AssetGenResponse, AssetGenError>,
    {
        let resp = invoke(&self.offline_provider)?;
        self.record_route(&resp);
        Ok(resp)
    }

    fn dispatch_first_healthy<F>(
        &mut self,
        op: AssetGenOperation,
        exclude_id: Option<&str>,
        invoke: &F,
    ) -> Result<AssetGenResponse, AssetGenError>
    where
        F: Fn(&dyn AssetGenProvider) -> Result<AssetGenResponse, AssetGenError>,
    {
        let mut outcome = None;
        for (id, provider) in &self.providers {
            if exclude_id == Some(id.as_str()) {
                continue;
            }
            if provider.health_check().state != AssetGenHealthState::Healthy {
                continue;
            }
            if !provider.capabilities().supports(op) {
                continue;
            }
            match invoke(provider.as_ref()) {
                Ok(resp) => {
                    outcome = Some(Ok(resp));
                    break;
                }
                Err(err) if err.is_fallback_eligible() => continue,
                Err(err) => {
                    outcome = Some(Err(err));
                    break;
                }
            }
        }
        match outcome {
            Some(Ok(resp)) => {
                self.record_route(&resp);
                Ok(resp)
            }
            Some(Err(err)) => Err(err),
            None => self.dispatch_offline(invoke),
        }
    }

    fn dispatch<F>(
        &mut self,
        op: AssetGenOperation,
        invoke: F,
    ) -> Result<AssetGenResponse, AssetGenError>
    where
        F: Fn(&dyn AssetGenProvider) -> Result<AssetGenResponse, AssetGenError>,
    {
        let Some(active_id) = self.active_provider_id.clone() else {
            return match self.fallback_policy {
                FallbackPolicy::Strict => Err(AssetGenError::offline(
                    None::<&str>,
                    "no active asset-generation provider configured",
                )),
                FallbackPolicy::FallbackToOffline => self.dispatch_offline(&invoke),
                FallbackPolicy::FallbackToFirstHealthy => {
                    self.dispatch_first_healthy(op, None, &invoke)
                }
            };
        };

        let primary_attempt = match self.providers.get(&active_id) {
            None => {
                if active_id == OFFLINE_PROVIDER_ID {
                    return match self.fallback_policy {
                        FallbackPolicy::Strict | FallbackPolicy::FallbackToOffline => {
                            self.dispatch_offline(&invoke)
                        }
                        FallbackPolicy::FallbackToFirstHealthy => {
                            self.dispatch_first_healthy(op, Some(OFFLINE_PROVIDER_ID), &invoke)
                        }
                    };
                }
                return match self.fallback_policy {
                    FallbackPolicy::Strict => Err(AssetGenError::provider_not_found(active_id)),
                    FallbackPolicy::FallbackToOffline => self.dispatch_offline(&invoke),
                    FallbackPolicy::FallbackToFirstHealthy => {
                        self.dispatch_first_healthy(op, Some(&active_id), &invoke)
                    }
                };
            }
            Some(provider) => {
                let health = provider.health_check();
                if health.state == AssetGenHealthState::Offline {
                    PrimaryAttempt::Offline(health.message)
                } else if !provider.capabilities().supports(op) {
                    PrimaryAttempt::Unsupported
                } else {
                    PrimaryAttempt::Dispatched(invoke(provider.as_ref()))
                }
            }
        };

        match primary_attempt {
            PrimaryAttempt::Dispatched(Ok(resp)) => {
                self.record_route(&resp);
                Ok(resp)
            }
            PrimaryAttempt::Dispatched(Err(err)) if !err.is_fallback_eligible() => Err(err),
            PrimaryAttempt::Dispatched(Err(err)) => match self.fallback_policy {
                FallbackPolicy::Strict => Err(err),
                FallbackPolicy::FallbackToOffline => self.dispatch_offline(&invoke),
                FallbackPolicy::FallbackToFirstHealthy => {
                    self.dispatch_first_healthy(op, Some(&active_id), &invoke)
                }
            },
            PrimaryAttempt::Offline(message) => match self.fallback_policy {
                FallbackPolicy::Strict => Err(AssetGenError::offline(Some(active_id), message)),
                FallbackPolicy::FallbackToOffline => self.dispatch_offline(&invoke),
                FallbackPolicy::FallbackToFirstHealthy => {
                    self.dispatch_first_healthy(op, Some(&active_id), &invoke)
                }
            },
            PrimaryAttempt::Unsupported => match self.fallback_policy {
                FallbackPolicy::Strict | FallbackPolicy::FallbackToOffline => {
                    Err(AssetGenError::unsupported(Some(active_id), op))
                }
                FallbackPolicy::FallbackToFirstHealthy => {
                    self.dispatch_first_healthy(op, Some(&active_id), &invoke)
                }
            },
        }
    }
}
