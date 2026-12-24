use super::*;
use crate::daw_workspace::samples_to_time;

/// Twelve seconds of silence: too large to embed in a `.bssession`.
fn long_song() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    let frames = vec![[0, 0]; 12 * DAW_SAMPLE_RATE as usize];
    let ws = app.open_daw_workspace().expect("open DAW v2");
    ws.set_duration(samples_to_time(frames.len() as i64).unwrap())
        .unwrap();
    ws.record_audio_take("long", samples_to_time(0).unwrap(), &frames)
        .unwrap();
    app
}

#[test]
fn archive_round_trips_a_song_the_session_refuses() {
    let mut app = long_song();
    for refused in [capture(&app), dirty_digest(&app)] {
        assert!(refused.unwrap_err().contains("embeddable limit"));
    }
    let payload = capture_archive(&app).unwrap().expect("open DAW");
    assert!(payload.len() > MAX_PAYLOAD_BYTES);
    assert!(prepare(&payload).unwrap_err().contains("exceeds limit"));

    let mut fresh = DesktopStudioApp::new_cpu_preview();
    install(&mut fresh, prepare_archive(&payload).unwrap());
    assert!(
        fresh.daw_workspace().unwrap().save_daw_bytes().unwrap()
            == app.daw_workspace().unwrap().save_daw_bytes().unwrap()
    );
    // Not `assert_eq!`: a failure would print the whole song.
    assert!(capture_archive(&fresh).unwrap() == Some(payload));

    let saved = tracking_digest(&app).unwrap();
    assert!(saved.is_some());
    assert_eq!(tracking_digest(&fresh).unwrap(), saved);
    app.daw_workspace_mut().unwrap().set_bpm(136.0).unwrap();
    assert_ne!(tracking_digest(&app).unwrap(), saved);
}

#[test]
fn archive_text_and_digest_match_the_session_form_when_it_fits() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(capture_archive(&app).unwrap(), None);
    assert_eq!(tracking_digest(&app).unwrap(), None);

    app.select_studio(StudioId::Audio);
    app.open_daw_workspace().unwrap();
    let payload = capture(&app).unwrap().expect("open DAW");
    assert_eq!(capture_archive(&app).unwrap().as_ref(), Some(&payload));
    assert_eq!(tracking_digest(&app).unwrap(), dirty_digest(&app).unwrap());
    assert!(prepare_archive(&payload).unwrap().daw_v2().is_some());
    assert!(prepare_archive("").unwrap_err().contains("empty"));
}
