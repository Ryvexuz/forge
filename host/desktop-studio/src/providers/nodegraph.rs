//! `nodegraph.execute_wasm` provider (`wasmi_sandbox`) enforcing Wave 7A ceilings.

use agent_api::{
    AgentError, CapabilityContract, CapabilityOutcome, CapabilityProvider, ContractParameter,
    MAX_WASM_FUEL_CEILING, MAX_WASM_MEMORY_BYTES, MAX_WASM_PAYLOAD_BYTES, OutputFieldSpec,
    OutputShapeSpec, ProviderRegistry, ValidatedParams,
};
use nodegraph::value::{Value as NgValue, ValueType as NgValueType};
use nodegraph::wasm_sandbox::{WasmLimits, WasmNodeSandbox, WasmiSandbox};

use super::contract_from_registry;

/// Minimal valid WASM 1.0 module exporting `eval(f64, f64) -> f64` computing `a * 2.0 + b`.
const DEFAULT_EVAL_WASM: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // WASM magic + v1
    0x01, 0x07, 0x01, 0x60, 0x02, 0x7c, 0x7c, 0x01, 0x7c, // Type section: (f64, f64) -> f64
    0x03, 0x02, 0x01, 0x00, // Function section: func 0 -> type 0
    0x07, 0x08, 0x01, 0x04, b'e', b'v', b'a', b'l', 0x00, 0x00, // Export section: "eval" -> func 0
    0x0a, 0x13, 0x01, 0x11, 0x00, // Code section: 1 func, 17-byte body, 0 locals
    0x20, 0x00, // local.get 0
    0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40, // f64.const 2.0
    0xa2, // f64.mul
    0x20, 0x01, // local.get 1
    0xa0, // f64.add
    0x0b, // end
];

pub fn register(reg: &mut ProviderRegistry) {
    reg.register(Box::new(WasmiSandboxProvider::new()))
        .expect("register nodegraph.execute_wasm/wasmi_sandbox");
}

pub struct WasmiSandboxProvider {
    contract: CapabilityContract,
}

impl WasmiSandboxProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "nodegraph.execute_wasm",
            "wasmi_sandbox",
            &["eval_node"],
            vec![
                ContractParameter::float_finite("a", "First f64 input operand (must be finite)", 3.5),
                ContractParameter::float_finite(
                    "b",
                    "Second f64 input operand (must be finite)",
                    1.25,
                ),
                ContractParameter::string_opt(
                    "export_name",
                    "Exported WASM function name",
                    "eval",
                ),
                ContractParameter::uint_strict(
                    "max_fuel",
                    "Instruction fuel budget (strict 1..=1_000_000)",
                    100_000,
                    1,
                    MAX_WASM_FUEL_CEILING,
                ),
                ContractParameter::uint_strict(
                    "max_memory_bytes",
                    "Linear memory ceiling in bytes (strict 1..=16 MiB)",
                    MAX_WASM_MEMORY_BYTES as u64,
                    1,
                    MAX_WASM_MEMORY_BYTES as u64,
                ),
                ContractParameter::hex_bytes_opt(
                    "wasm_hex",
                    "Hex-encoded WASM 1.0 module (max 256 KiB decoded)",
                    DEFAULT_EVAL_WASM,
                    MAX_WASM_PAYLOAD_BYTES,
                ),
            ],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("result_f64", "f64", "Returned f64 node output"),
                    OutputFieldSpec::new("fuel_limit", "f64", "Enforced fuel limit"),
                ],
                vec![
                    OutputFieldSpec::new("sandbox", "string", "wasmi"),
                    OutputFieldSpec::new("export", "string", "Invoked WASM export name"),
                ],
                false,
            ),
            &[
                "reject_unknown_keys",
                "reject_wrong_types",
                "reject_non_finite_floats",
                "wasm_payload_ceiling_262144_bytes",
                "wasm_fuel_ceiling_1000000",
                "wasm_memory_ceiling_16_mib",
            ],
        );
        Self { contract }
    }
}

impl Default for WasmiSandboxProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for WasmiSandboxProvider {
    fn capability_id(&self) -> &'static str {
        "nodegraph.execute_wasm"
    }

    fn backend_id(&self) -> &'static str {
        "wasmi_sandbox"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let a = params.req_f64("a")?;
        let b = params.req_f64("b")?;
        let export_name = params.req_str("export_name")?;
        let max_fuel = params.req_u64("max_fuel")?;
        let max_memory_bytes = params.req_usize("max_memory_bytes")?;
        let wasm_bytes = params.req_bytes("wasm_hex")?;

        let sandbox = WasmiSandbox::new();
        let outputs = sandbox
            .eval_node(
                wasm_bytes,
                export_name,
                &[NgValue::F64(a), NgValue::F64(b)],
                &[NgValueType::F64],
                WasmLimits {
                    max_fuel,
                    max_memory_bytes,
                },
            )
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let out_val = match outputs.first() {
            Some(NgValue::F64(v)) => *v,
            other => {
                return Err(AgentError::ValidationFailed(format!(
                    "unexpected wasmi output: {other:?}"
                )));
            }
        };

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics.insert("result_f64".into(), out_val);
        out.metrics.insert("fuel_limit".into(), max_fuel as f64);
        out.details
            .insert("sandbox".into(), sandbox.backend_name().to_string());
        out.details
            .insert("export".into(), export_name.to_string());
        Ok(out)
    }
}
