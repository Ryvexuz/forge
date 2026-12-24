//! Deterministic provider registry, health probing, fallback routing, and job tracking.

use std::{
    collections::BTreeMap,
    hash::{Hash, Hasher},
};

use foundation::sha256::Sha256Hasher;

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
    // Native IDs are scoped to a provider registration. Never select an
    // owner by insertion order, current selection, or a provider-supplied ID.
    job_routes: BTreeMap<AssetGenJobId, BTreeMap<String, JobRoute>>,
}

// A repeated deterministic submission can legitimately return the same ID.
// Keep only a digest of the typed request, without retaining prompts or images.
// This key is process-local and never persisted or sent to a provider.
#[derive(Default)]
struct RequestDigest(Sha256Hasher);

impl Hasher for RequestDigest {
    fn write(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    fn finish(&self) -> u64 {
        u64::from_le_bytes(self.0.clone().finalize()[..8].try_into().unwrap())
    }
}

#[derive(PartialEq, Eq)]
enum JobRoute {
    Bound(AssetGenOperation, [u8; 32]),
    Retired,
    Ambiguous,
}

type Dispatch = Result<(String, AssetGenResponse), AssetGenError>;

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
        if self.providers.contains_key(&id) {
            self.retire_routes(&id);
        }
        self.providers.insert(id, provider)
    }

    /// Removes a provider by ID. Clears `active_provider_id` if the removed provider was active.
    pub fn unregister(&mut self, id: &str) -> Option<Box<dyn AssetGenProvider>> {
        if self.active_provider_id.as_deref() == Some(id) {
            self.active_provider_id = None;
        }
        let removed = self.providers.remove(id)?;
        self.retire_routes(id);
        Some(removed)
    }

    fn retire_routes(&mut self, id: &str) {
        for owners in self.job_routes.values_mut() {
            if let Some(route) = owners.get_mut(id) {
                *route = JobRoute::Retired;
            }
        }
    }

    /// Clears selection without unregistering a provider or losing job routes.
    pub fn clear_active(&mut self) {
        self.active_provider_id = None;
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

    /// Returns an owner only when the bare ID resolves unambiguously.
    pub fn job_provider(&self, job_id: &AssetGenJobId) -> Option<&str> {
        self.resolve_job(None, job_id).ok().map(|(owner, _)| owner)
    }

    /// Resolves a registered job without contacting any provider. Supplying
    /// its owner disambiguates native IDs shared by different providers.
    pub fn resolve_job(
        &self,
        provider_id: Option<&str>,
        job_id: &AssetGenJobId,
    ) -> Result<(&str, AssetGenOperation), AssetGenError> {
        let missing = || AssetGenError::job_not_found(provider_id, job_id);
        let owners = self.job_routes.get(job_id).ok_or_else(missing)?;
        let (owner, route) = match provider_id {
            Some(id) => owners.get_key_value(id).ok_or_else(missing)?,
            None if owners.len() == 1 => owners.first_key_value().unwrap(),
            None => {
                return Err(AssetGenError::invalid_request(format!(
                    "job '{job_id}' is ambiguous across providers. Specify the provider ID"
                )));
            }
        };
        match route {
            JobRoute::Bound(op, _) => Ok((owner, *op)),
            JobRoute::Retired if self.providers.contains_key(owner) => {
                Err(AssetGenError::invalid_request(format!(
                    "job '{job_id}' belongs to a previous registration of provider '{owner}'"
                )))
            }
            JobRoute::Retired => Err(AssetGenError::provider_not_found(owner)),
            JobRoute::Ambiguous => Err(AssetGenError::invalid_request(format!(
                "job '{job_id}' is ambiguous within provider '{owner}'"
            ))),
        }
    }

    /// Validates and routes an image-generation request.
    pub fn generate_image(
        &mut self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let key = (
            &req.prompt,
            &req.negative_prompt,
            req.width,
            req.height,
            req.seed,
            req.steps,
            req.guidance_scale.map(f32::to_bits),
            &req.format,
            &req.extra,
        );
        self.dispatch(AssetGenOperation::GenerateImage, key, |p| {
            p.generate_image(req)
        })
    }

    /// Validates and routes an image-editing request.
    pub fn edit_image(
        &mut self,
        req: &EditImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let key = (
            &req.source_image,
            &req.mask_image,
            &req.prompt,
            req.strength.to_bits(),
            req.seed,
            req.steps,
            &req.format,
            &req.extra,
        );
        self.dispatch(AssetGenOperation::EditImage, key, |p| p.edit_image(req))
    }

    /// Validates and routes an image-to-3D request.
    pub fn image_to_3d(
        &mut self,
        req: &ImageTo3dRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let key = (
            &req.source_image,
            &req.prompt,
            req.target_polycount,
            req.seed,
            &req.mesh_format,
            req.generate_textures,
            &req.extra,
        );
        self.dispatch(AssetGenOperation::ImageTo3d, key, |p| p.image_to_3d(req))
    }

    /// Validates and routes a background-removal request.
    pub fn remove_bg(&mut self, req: &RemoveBgRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let key = (
            &req.source_image,
            req.alpha_matting,
            &req.format,
            &req.extra,
        );
        self.dispatch(AssetGenOperation::RemoveBg, key, |p| p.remove_bg(req))
    }

    /// Queries the sole owner of a native ID. No fallback or route mutation.
    pub fn job_status(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        self.query_job(None, job_id, false)
    }

    /// Queries one provider's recorded job even if other providers use the same ID.
    pub fn job_status_for(
        &self,
        provider_id: &str,
        job_id: &AssetGenJobId,
    ) -> Result<AssetGenJobStatus, AssetGenError> {
        self.query_job(Some(provider_id), job_id, false)
    }

    /// Requests cancellation only when the bare job ID has a single owner.
    pub fn cancel_job(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        self.query_job(None, job_id, true)
    }

    /// Requests cancellation of one provider's recorded job.
    pub fn cancel_job_for(
        &self,
        provider_id: &str,
        job_id: &AssetGenJobId,
    ) -> Result<AssetGenJobStatus, AssetGenError> {
        self.query_job(Some(provider_id), job_id, true)
    }

    fn query_job(
        &self,
        provider_id: Option<&str>,
        job_id: &AssetGenJobId,
        cancel: bool,
    ) -> Result<AssetGenJobStatus, AssetGenError> {
        let (owner, op) = self.resolve_job(provider_id, job_id)?;
        let provider = self
            .providers
            .get(owner)
            .ok_or_else(|| AssetGenError::provider_not_found(owner))?;
        let status = if cancel {
            provider.cancel_job(job_id)?
        } else {
            provider.job_status(job_id)?
        };
        if status.provider_id != owner || status.job_id != *job_id || status.operation != op {
            return Err(AssetGenError::backend_failure(
                Some(owner),
                "job_identity_mismatch",
                format!("response does not match provider '{owner}' job '{job_id}' ({op})"),
                false,
            ));
        }
        Ok(status)
    }

    fn dispatch<F>(
        &mut self,
        op: AssetGenOperation,
        request: impl Hash,
        invoke: F,
    ) -> Result<AssetGenResponse, AssetGenError>
    where
        F: Fn(&dyn AssetGenProvider) -> Result<AssetGenResponse, AssetGenError>,
    {
        let (owner, resp) = self.route_request(op, invoke)?;
        // Submission already ran. A bad identity must not trigger a second
        // dispatch, nor can it register a route on a different provider.
        if resp.provider_id != owner || resp.operation != op || resp.job_id.0.trim().is_empty() {
            return Err(AssetGenError::backend_failure(
                Some(&owner),
                "job_identity_mismatch",
                format!("invalid job identity returned by provider '{owner}' for {op}"),
                false,
            ));
        }

        let mut key = RequestDigest::default();
        request.hash(&mut key);
        let route = JobRoute::Bound(op, key.0.finalize());
        self.job_routes
            .entry(resp.job_id.clone())
            .or_default()
            .entry(owner)
            .and_modify(|previous| {
                if *previous != route {
                    *previous = JobRoute::Ambiguous;
                }
            })
            .or_insert(route);
        Ok(resp)
    }

    fn dispatch_offline<F>(&self, invoke: &F) -> Dispatch
    where
        F: Fn(&dyn AssetGenProvider) -> Result<AssetGenResponse, AssetGenError>,
    {
        invoke(&self.offline_provider).map(|resp| (OFFLINE_PROVIDER_ID.to_owned(), resp))
    }

    fn dispatch_first_healthy<F>(
        &self,
        op: AssetGenOperation,
        exclude_id: Option<&str>,
        invoke: &F,
    ) -> Dispatch
    where
        F: Fn(&dyn AssetGenProvider) -> Result<AssetGenResponse, AssetGenError>,
    {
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
                Ok(resp) => return Ok((id.clone(), resp)),
                Err(err) if err.is_fallback_eligible() => continue,
                Err(err) => return Err(err),
            }
        }
        self.dispatch_offline(invoke)
    }

    fn route_request<F>(&self, op: AssetGenOperation, invoke: F) -> Dispatch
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
            PrimaryAttempt::Dispatched(Ok(resp)) => Ok((active_id, resp)),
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
