use audio_dsp::block::Block;
use audio_dsp::graph::{MixerGraph, NodeId, NodeKind};
use audio_dsp::processor::{DspError, Processor};
use std::cell::RefCell;
use std::rc::Rc;

struct OrderRecorder {
    id: NodeId,
    log: Rc<RefCell<Vec<NodeId>>>,
}

impl Processor for OrderRecorder {
    fn prepare(&mut self, _sample_rate: u32, _max_frames: usize) -> Result<(), DspError> {
        Ok(())
    }

    fn process(&mut self, _block: &mut Block) -> Result<(), DspError> {
        self.log.borrow_mut().push(self.id);
        Ok(())
    }
}

#[test]
fn graph_evaluates_in_topological_order() {
    let mut graph = MixerGraph::new();
    // Create Master and Bus before tracks so IDs are intentionally reversed vs dependency order.
    let master = graph.add_node("master", NodeKind::Master).expect("master");
    let bus = graph.add_node("bus0", NodeKind::Bus(0)).expect("bus");
    graph.add_edge(bus, master).expect("bus->master");

    let mut track_ids = Vec::with_capacity(64);
    for t in 0..64 {
        let tid = graph
            .add_node(format!("track_{t}"), NodeKind::Track(t as u32))
            .expect("track");
        graph.add_edge(tid, bus).expect("track->bus");
        track_ids.push(tid);
    }

    let log = Rc::new(RefCell::new(Vec::new()));
    let mut processors: Vec<Option<Box<dyn Processor>>> = (0..graph.node_count())
        .map(|id| {
            Some(Box::new(OrderRecorder {
                id,
                log: Rc::clone(&log),
            }) as Box<dyn Processor>)
        })
        .collect();

    let src = Block::from_interleaved(8, 2, 48_000, vec![0.5; 16]).expect("src");
    let track_inputs: Vec<(NodeId, &Block)> = track_ids.iter().map(|&id| (id, &src)).collect();
    let mut master_out = Block::new(8, 2, 48_000).expect("master_out");

    let order = graph
        .evaluate(&track_inputs, &mut processors, &mut master_out)
        .expect("evaluate topological graph");
    assert_eq!(order.len(), 66);

    let recorded = log.borrow();
    assert_eq!(recorded.as_slice(), order.as_slice());

    let bus_pos = recorded.iter().position(|&id| id == bus).expect("bus pos");
    let master_pos = recorded
        .iter()
        .position(|&id| id == master)
        .expect("master pos");
    for tid in &track_ids {
        let pos = recorded.iter().position(|id| id == tid).expect("track pos");
        assert!(pos < bus_pos, "track {tid} evaluated after bus");
    }
    assert!(bus_pos < master_pos, "bus evaluated after master");

    // 64 tracks each feeding 0.5 sum to 32.0 at master.
    assert_eq!(master_out.samples()[0], 32.0);
}

#[test]
fn graph_rejects_cycles() {
    let mut graph = MixerGraph::new();
    let a = graph.add_node("a", NodeKind::Track(0)).expect("a");
    let b = graph.add_node("b", NodeKind::Bus(0)).expect("b");
    let c = graph.add_node("c", NodeKind::Master).expect("c");

    graph.add_edge(a, b).expect("a->b");
    graph.add_edge(b, c).expect("b->c");
    graph.add_edge(c, a).expect("c->a");

    let err = graph.eval_order().expect_err("3-node cycle must fail");
    assert!(matches!(err, DspError::CycleDetected { ref nodes } if nodes.len() == 3));

    // Self-loop must also be rejected without hanging.
    let mut self_loop = MixerGraph::new();
    let n = self_loop.add_node("self", NodeKind::Master).expect("self");
    self_loop.add_edge(n, n).expect("self->self");
    let err2 = self_loop.eval_order().expect_err("self-loop must fail");
    assert!(matches!(err2, DspError::CycleDetected { .. }));

    // Duplicate node name must be rejected.
    let dup = self_loop
        .add_node("self", NodeKind::Track(1))
        .expect_err("duplicate node");
    assert!(matches!(dup, DspError::DuplicateNode(_)));
}
