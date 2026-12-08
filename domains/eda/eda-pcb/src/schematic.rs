use std::collections::{BTreeMap, BTreeSet};

use crate::error::EdaError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NetId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinDirection {
    Input,
    Output,
    Bidirectional,
    PowerIn,
    PowerOut,
    Passive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchematicPin {
    pub name: String,
    pub direction: PinDirection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchematicComponent {
    pub refdes: String,
    pub footprint: String,
    pub value: String,
    pub pins: Vec<SchematicPin>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PinRef {
    pub refdes: String,
    pub pin: String,
}

impl PinRef {
    pub fn new(refdes: impl Into<String>, pin: impl Into<String>) -> Self {
        Self {
            refdes: refdes.into(),
            pin: pin.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchematicNet {
    pub name: String,
    pub pins: Vec<PinRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Schematic {
    pub components: Vec<SchematicComponent>,
    pub nets: Vec<SchematicNet>,
}

impl Schematic {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_component(&mut self, comp: SchematicComponent) -> Result<(), EdaError> {
        if comp.refdes.trim().is_empty() {
            return Err(EdaError::invalid_input(
                "Schematic::add_component",
                "component refdes cannot be empty",
            ));
        }
        if comp.footprint.trim().is_empty() {
            return Err(EdaError::invalid_input(
                "Schematic::add_component",
                format!("component `{}` footprint cannot be empty", comp.refdes),
            ));
        }
        if self.components.iter().any(|c| c.refdes == comp.refdes) {
            return Err(EdaError::invalid_input(
                "Schematic::add_component",
                format!("duplicate component refdes `{}`", comp.refdes),
            ));
        }
        if comp.pins.is_empty() {
            return Err(EdaError::invalid_input(
                "Schematic::add_component",
                format!("component `{}` must have at least one pin", comp.refdes),
            ));
        }
        let mut seen_pins = BTreeSet::new();
        for pin in &comp.pins {
            if pin.name.trim().is_empty() {
                return Err(EdaError::invalid_input(
                    "Schematic::add_component",
                    format!("component `{}` has an empty pin name", comp.refdes),
                ));
            }
            if !seen_pins.insert(pin.name.as_str()) {
                return Err(EdaError::invalid_input(
                    "Schematic::add_component",
                    format!(
                        "component `{}` has duplicate pin `{}`",
                        comp.refdes, pin.name
                    ),
                ));
            }
        }
        self.components.push(comp);
        Ok(())
    }

    pub fn add_net(&mut self, net: SchematicNet) -> Result<(), EdaError> {
        if net.name.trim().is_empty() {
            return Err(EdaError::invalid_input(
                "Schematic::add_net",
                "net name cannot be empty",
            ));
        }
        if self.nets.iter().any(|n| n.name == net.name) {
            return Err(EdaError::invalid_input(
                "Schematic::add_net",
                format!("duplicate net name `{}`", net.name),
            ));
        }
        let mut pin_lookup = BTreeSet::new();
        for comp in &self.components {
            for pin in &comp.pins {
                pin_lookup.insert((comp.refdes.as_str(), pin.name.as_str()));
            }
        }
        let mut assigned_elsewhere = BTreeSet::new();
        for existing in &self.nets {
            for pr in &existing.pins {
                assigned_elsewhere.insert(pr);
            }
        }
        let mut seen_in_net = BTreeSet::new();
        for pr in &net.pins {
            if !pin_lookup.contains(&(pr.refdes.as_str(), pr.pin.as_str())) {
                return Err(EdaError::invalid_input(
                    "Schematic::add_net",
                    format!(
                        "net `{}` references unknown pin `{}.{}`",
                        net.name, pr.refdes, pr.pin
                    ),
                ));
            }
            if !seen_in_net.insert(pr) {
                return Err(EdaError::invalid_input(
                    "Schematic::add_net",
                    format!(
                        "net `{}` contains duplicate pin `{}.{}`",
                        net.name, pr.refdes, pr.pin
                    ),
                ));
            }
            if assigned_elsewhere.contains(pr) {
                return Err(EdaError::invalid_input(
                    "Schematic::add_net",
                    format!(
                        "pin `{}.{}` is already assigned to another net",
                        pr.refdes, pr.pin
                    ),
                ));
            }
        }
        self.nets.push(net);
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetlistEntry {
    pub id: NetId,
    pub name: String,
    pub pins: Vec<PinRef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Netlist {
    pub nets: Vec<NetlistEntry>,
    pub pin_to_net: BTreeMap<PinRef, NetId>,
}

fn build_pin_directory(
    schematic: &Schematic,
) -> Result<BTreeMap<PinRef, PinDirection>, EdaError> {
    if schematic.components.is_empty() {
        return Err(EdaError::erc("schematic has no components"));
    }
    let mut dir_map = BTreeMap::new();
    let mut seen_refdes = BTreeSet::new();
    for comp in &schematic.components {
        if comp.refdes.trim().is_empty() {
            return Err(EdaError::erc("component has empty refdes"));
        }
        if !seen_refdes.insert(comp.refdes.as_str()) {
            return Err(EdaError::erc(format!(
                "duplicate component refdes `{}`",
                comp.refdes
            )));
        }
        let mut seen_pins = BTreeSet::new();
        for pin in &comp.pins {
            if pin.name.trim().is_empty() {
                return Err(EdaError::erc(format!(
                    "component `{}` has empty pin name",
                    comp.refdes
                )));
            }
            if !seen_pins.insert(pin.name.as_str()) {
                return Err(EdaError::erc(format!(
                    "component `{}` has duplicate pin `{}`",
                    comp.refdes, pin.name
                )));
            }
            dir_map.insert(PinRef::new(&comp.refdes, &pin.name), pin.direction);
        }
    }
    Ok(dir_map)
}

pub fn run_erc(schematic: &Schematic) -> Result<(), EdaError> {
    let pin_dirs = build_pin_directory(schematic)?;
    let mut seen_nets = BTreeSet::new();
    let mut pin_owner: BTreeMap<&PinRef, &str> = BTreeMap::new();

    for net in &schematic.nets {
        if net.name.trim().is_empty() {
            return Err(EdaError::erc("net has empty name"));
        }
        if !seen_nets.insert(net.name.as_str()) {
            return Err(EdaError::erc(format!("duplicate net `{}`", net.name)));
        }
        if net.pins.len() < 2 {
            return Err(EdaError::erc(format!(
                "net `{}` has {} pin(s); at least 2 pins required (no single-pin/dangling nets)",
                net.name,
                net.pins.len()
            )));
        }

        let mut driver_count = 0usize;
        let mut has_power_in = false;
        let mut has_power_out = false;
        let mut seen_in_net = BTreeSet::new();

        for pr in &net.pins {
            if !seen_in_net.insert(pr) {
                return Err(EdaError::erc(format!(
                    "net `{}` lists pin `{}.{}` more than once",
                    net.name, pr.refdes, pr.pin
                )));
            }
            if let Some(prev_net) = pin_owner.insert(pr, net.name.as_str()) {
                return Err(EdaError::erc(format!(
                    "pin `{}.{}` belongs to both net `{}` and net `{}`",
                    pr.refdes, pr.pin, prev_net, net.name
                )));
            }
            let Some(&dir) = pin_dirs.get(pr) else {
                return Err(EdaError::erc(format!(
                    "net `{}` references missing pin `{}.{}`",
                    net.name, pr.refdes, pr.pin
                )));
            };
            match dir {
                PinDirection::Output => {
                    driver_count += 1;
                }
                PinDirection::PowerOut => {
                    driver_count += 1;
                    has_power_out = true;
                }
                PinDirection::PowerIn => {
                    has_power_in = true;
                }
                PinDirection::Input | PinDirection::Bidirectional | PinDirection::Passive => {}
            }
        }

        if driver_count > 1 {
            return Err(EdaError::erc(format!(
                "net `{}` has {driver_count} conflicting Output/PowerOut drivers",
                net.name
            )));
        }
        if has_power_in && !has_power_out {
            return Err(EdaError::erc(format!(
                "power net `{}` has PowerIn pin(s) without a PowerOut source",
                net.name
            )));
        }
    }

    Ok(())
}

pub fn compile_netlist(schematic: &Schematic) -> Result<Netlist, EdaError> {
    run_erc(schematic)?;
    let mut nets = Vec::with_capacity(schematic.nets.len());
    let mut pin_to_net = BTreeMap::new();

    for (idx, net) in schematic.nets.iter().enumerate() {
        let id = u32::try_from(idx).map(NetId).map_err(|_| {
            EdaError::resource_limit("net count exceeds u32 NetId capacity")
        })?;
        for pr in &net.pins {
            pin_to_net.insert(pr.clone(), id);
        }
        nets.push(NetlistEntry {
            id,
            name: net.name.clone(),
            pins: net.pins.clone(),
        });
    }

    Ok(Netlist { nets, pin_to_net })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_component(refdes: &str, p1: PinDirection, p2: PinDirection) -> SchematicComponent {
        SchematicComponent {
            refdes: refdes.to_string(),
            footprint: "0603".to_string(),
            value: "10k".to_string(),
            pins: vec![
                SchematicPin {
                    name: "1".to_string(),
                    direction: p1,
                },
                SchematicPin {
                    name: "2".to_string(),
                    direction: p2,
                },
            ],
        }
    }

    #[test]
    fn valid_schematic_passes_erc_and_compiles() {
        let mut sch = Schematic::new();
        sch.add_component(sample_component("U1", PinDirection::PowerOut, PinDirection::Output))
            .unwrap();
        sch.add_component(sample_component("U2", PinDirection::PowerIn, PinDirection::Input))
            .unwrap();
        sch.add_net(SchematicNet {
            name: "VCC".to_string(),
            pins: vec![PinRef::new("U1", "1"), PinRef::new("U2", "1")],
        })
        .unwrap();
        sch.add_net(SchematicNet {
            name: "SIG".to_string(),
            pins: vec![PinRef::new("U1", "2"), PinRef::new("U2", "2")],
        })
        .unwrap();

        run_erc(&sch).unwrap();
        let netlist = compile_netlist(&sch).unwrap();
        assert_eq!(netlist.nets.len(), 2);
        assert_eq!(netlist.pin_to_net.get(&PinRef::new("U2", "2")), Some(&NetId(1)));
    }

    #[test]
    fn erc_rejects_single_pin_net_multi_driver_and_unpowered_powerin() {
        let mut sch1 = Schematic::new();
        sch1.add_component(sample_component("R1", PinDirection::Passive, PinDirection::Passive))
            .unwrap();
        sch1.add_net(SchematicNet {
            name: "N1".to_string(),
            pins: vec![PinRef::new("R1", "1")],
        })
        .unwrap();
        assert!(matches!(run_erc(&sch1), Err(EdaError::ErcViolation { .. })));

        let mut sch2 = Schematic::new();
        sch2.add_component(sample_component("U1", PinDirection::Output, PinDirection::Passive))
            .unwrap();
        sch2.add_component(sample_component("U2", PinDirection::Output, PinDirection::Passive))
            .unwrap();
        sch2.add_net(SchematicNet {
            name: "CONFLICT".to_string(),
            pins: vec![PinRef::new("U1", "1"), PinRef::new("U2", "1")],
        })
        .unwrap();
        assert!(matches!(run_erc(&sch2), Err(EdaError::ErcViolation { .. })));

        let mut sch3 = Schematic::new();
        sch3.add_component(sample_component("U1", PinDirection::PowerIn, PinDirection::Passive))
            .unwrap();
        sch3.add_component(sample_component("R1", PinDirection::Passive, PinDirection::Passive))
            .unwrap();
        sch3.add_net(SchematicNet {
            name: "UNPOWERED".to_string(),
            pins: vec![PinRef::new("U1", "1"), PinRef::new("R1", "1")],
        })
        .unwrap();
        assert!(matches!(run_erc(&sch3), Err(EdaError::ErcViolation { .. })));
    }
}
