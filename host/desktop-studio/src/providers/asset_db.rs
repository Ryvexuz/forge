//! `asset_db.query` providers (`rkyv_lz4`, `bsdb_v1`).

use std::collections::BTreeMap;

use agent_api::{
    AgentError, AgentSession, CapabilityContract, CapabilityOutcome, CapabilityProvider,
    ContractParameter, OutputFieldSpec, OutputShapeSpec, PolicyBudget, ProviderRegistry,
    PermissionScope, ValidatedParams,
};
use asset_db::{
    AssetKind, DEFAULT_MAX_DECOMPRESSED_BYTES, PackedCsrGraph, PackedCsrGraphSnapshot,
    decode_rkyv_lz4, encode_rkyv_lz4, sha256_hex,
};

use super::contract_from_registry;

pub fn register(reg: &mut ProviderRegistry) {
    reg.register(Box::new(RkyvLz4Provider::new()))
        .expect("register asset_db.query/rkyv_lz4");
    reg.register(Box::new(BsdbV1Provider::new()))
        .expect("register asset_db.query/bsdb_v1");
}

pub struct RkyvLz4Provider {
    contract: CapabilityContract,
}

impl RkyvLz4Provider {
    pub fn new() -> Self {
        let mut contract = contract_from_registry(
            "asset_db.query",
            "rkyv_lz4",
            &["snapshot_roundtrip"],
            vec![
                ContractParameter::uint_clamped(
                    "nodes",
                    "CSR DAG node count (clamped to 3..=1024)",
                    16,
                    3,
                    1024,
                ),
                ContractParameter::string_opt(
                    "output_uri",
                    "Destination AssetDb URI for encoded snapshot",
                    "assetdb://snapshots/graph.bsdc",
                ),
            ],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("node_count", "f64", "Roundtripped CSR node count"),
                    OutputFieldSpec::new("edge_count", "f64", "Roundtripped CSR edge count"),
                    OutputFieldSpec::new("archived_nodes", "f64", "Zero-copy archived node count"),
                    OutputFieldSpec::new("compressed_bytes", "f64", "LZ4 payload byte count"),
                    OutputFieldSpec::new("uncompressed_bytes", "f64", "Decompressed payload byte count"),
                    OutputFieldSpec::new("snapshot_node_match", "f64", "1.0 if snapshot matches node_count"),
                ],
                vec![
                    OutputFieldSpec::new("sha256", "string", "SHA-256 hex digest of compressed blob"),
                    OutputFieldSpec::new("codec", "string", "asset_db::codec::bsdc-rkyv-lz4"),
                ],
                true,
            ),
            &[
                "reject_unknown_keys",
                "reject_wrong_types",
                "decompression_size_guard",
            ],
        );
        contract.permission.allowed_modes = vec!["snapshot_publish".into()];
        Self { contract }
    }
}

impl Default for RkyvLz4Provider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for RkyvLz4Provider {
    fn capability_id(&self) -> &'static str {
        "asset_db.query"
    }

    fn backend_id(&self) -> &'static str {
        "rkyv_lz4"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let mut temp = AgentSession::new(PolicyBudget::default());
        self.execute_in_session(&mut temp, true, params)
    }

    fn execute_in_session(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        params: &ValidatedParams,
    ) -> Result<CapabilityOutcome, AgentError> {
        let n_nodes = params.req_usize("nodes")?;
        let uri = params.req_str("output_uri")?;
        let mut edges = Vec::with_capacity(n_nodes);
        for i in 0..(n_nodes - 1) {
            edges.push((i as u32, (i + 1) as u32));
        }
        let csr = PackedCsrGraph::from_dense_dag_edges(n_nodes as u32, &edges);
        let bytes = csr
            .to_rkyv_lz4_bytes()
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let validated = PackedCsrGraph::access_rkyv_lz4(&bytes, DEFAULT_MAX_DECOMPRESSED_BYTES)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let archived = validated
            .archived()
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let roundtrip =
            PackedCsrGraph::from_rkyv_lz4_bytes(&bytes, DEFAULT_MAX_DECOMPRESSED_BYTES)
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let snap: PackedCsrGraphSnapshot = roundtrip.to_snapshot();
        let reencoded =
            encode_rkyv_lz4(&snap).map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let decoded_snap: PackedCsrGraphSnapshot = decode_rkyv_lz4(&reencoded)
            .and_then(|a| a.deserialize())
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let sha = sha256_hex(&bytes);
        if !dry_run {
            let mut meta = BTreeMap::new();
            meta.insert("format".into(), "bsdc-rkyv-lz4".into());
            meta.insert("sha256".into(), sha.clone());
            session
                .doc
                .db
                .upsert(uri, AssetKind::Generic, bytes.clone(), meta);
        }

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.output_uri = Some(uri.to_string());
        out.metrics
            .insert("node_count".into(), roundtrip.node_count() as f64);
        out.metrics
            .insert("edge_count".into(), roundtrip.edge_count() as f64);
        out.metrics
            .insert("archived_nodes".into(), archived.idx_to_id.len() as f64);
        out.metrics
            .insert("compressed_bytes".into(), bytes.len() as f64);
        out.metrics
            .insert("uncompressed_bytes".into(), validated.uncompressed_len() as f64);
        out.metrics.insert(
            "snapshot_node_match".into(),
            if decoded_snap.idx_to_id.len() == n_nodes {
                1.0
            } else {
                0.0
            },
        );
        out.details.insert("sha256".into(), sha);
        out.details
            .insert("codec".into(), "asset_db::codec::bsdc-rkyv-lz4".into());
        Ok(out)
    }
}

pub struct BsdbV1Provider {
    contract: CapabilityContract,
}

impl BsdbV1Provider {
    pub fn new() -> Self {
        let mut contract = contract_from_registry(
            "asset_db.query",
            "bsdb_v1",
            &["count_assets"],
            vec![],
            OutputShapeSpec::backend_report(
                vec![OutputFieldSpec::new(
                    "asset_count",
                    "f64",
                    "Total records in session AssetDb",
                )],
                vec![OutputFieldSpec::new("store", "string", "asset_db::AssetDb")],
                false,
            ),
            &["reject_unknown_keys", "read_only"],
        );
        contract.permission.scope = PermissionScope::ReadOnly;
        contract.permission.allowed_modes = vec!["read_only".into()];
        Self { contract }
    }
}

impl Default for BsdbV1Provider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for BsdbV1Provider {
    fn capability_id(&self) -> &'static str {
        "asset_db.query"
    }

    fn backend_id(&self) -> &'static str {
        "bsdb_v1"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, _params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics.insert("asset_count".into(), 0.0);
        out.details.insert("store".into(), "asset_db::AssetDb".into());
        Ok(out)
    }

    fn execute_in_session(
        &self,
        session: &mut AgentSession,
        _dry_run: bool,
        _params: &ValidatedParams,
    ) -> Result<CapabilityOutcome, AgentError> {
        let count = session.doc.db.records().count();
        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics.insert("asset_count".into(), count as f64);
        out.details.insert("store".into(), "asset_db::AssetDb".into());
        Ok(out)
    }
}
