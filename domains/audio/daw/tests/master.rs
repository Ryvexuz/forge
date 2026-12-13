use daw::{BusSend, DawSession, MASTER_BUS, SessionError};

fn session() -> DawSession {
    let mut session = DawSession::new(48_000, 1, 3, 0.98);
    let track = session.add_track("Keyboard").unwrap();
    session.tracks.get_mut(&track).unwrap().audio_clip = vec![[0.25, -0.5]];
    session
}

#[test]
fn master_gain_precedes_limiting_and_master_mute_silences_both_channels() {
    let mut s = session();
    s.buses.get_mut(&MASTER_BUS).unwrap().gain = 0.5;
    let (audio, stats) = s.mixdown_stereo(1, 120.).unwrap();
    assert!((audio[0][0] - 0.125).abs() < 1e-12, "{audio:?}");
    assert!((audio[0][1] + 0.25).abs() < 1e-12);
    assert!((stats.peak - 0.25).abs() < 1e-12);
    s.buses.get_mut(&MASTER_BUS).unwrap().gain = 3.;
    let (audio, _) = s.mixdown_stereo(1, 120.).unwrap();
    assert!((audio[0][0] - 0.75).abs() < 1e-12);
    assert!((audio[0][1] + 0.98 * (1.5_f64 / 0.98).tanh()).abs() < 1e-12);
    s.buses.get_mut(&MASTER_BUS).unwrap().mute = true;
    let (audio, stats) = s.mixdown_stereo(1, 120.).unwrap();
    assert_eq!(audio, [[0., 0.]]);
    assert_eq!(stats.rms, 0.);
}

#[test]
fn malformed_routes_and_nonfinite_gain_are_rejected() {
    let mut s = session();
    let aux = s.add_bus("Aux", 0.5, 0, 0.).unwrap();
    s.buses.get_mut(&aux).unwrap().output_bus = 42;
    assert_eq!(s.mixdown_stereo(1, 120.), Err(SessionError::MissingBus(42)));
    let next = s.add_bus("Return", 0.5, 0, 0.).unwrap();
    assert_eq!(
        s.set_bus_output(next, aux),
        Err(SessionError::MissingBus(42))
    );
    s.buses.get_mut(&aux).unwrap().output_bus = aux;
    assert_eq!(s.set_bus_output(next, aux), Err(SessionError::RoutingCycle));
    s.set_bus_output(aux, MASTER_BUS).unwrap();
    s.add_send(
        1,
        BusSend {
            target_bus: aux,
            gain: 0.3,
            pre_fader: true,
        },
    )
    .unwrap();
    s.buses.remove(&aux);
    assert_eq!(
        s.mixdown_stereo(1, 120.),
        Err(SessionError::MissingBus(aux))
    );
    s.tracks.get_mut(&1).unwrap().sends.clear();
    s.buses.get_mut(&MASTER_BUS).unwrap().gain = f64::NAN;
    assert_eq!(s.mixdown_stereo(1, 120.), Err(SessionError::InvalidRange));
    s.buses.remove(&MASTER_BUS);
    assert_eq!(s.mixdown_stereo(1, 120.), Err(SessionError::MissingBus(0)));
}
