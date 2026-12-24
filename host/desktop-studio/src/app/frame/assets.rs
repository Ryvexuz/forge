//! Poll watched assets on the existing interactive frame cadence.
use super::DesktopStudioApp;

impl DesktopStudioApp {
    pub(super) fn poll_watched_assets_for_frame(&mut self) {
        if self.asset_sync.is_some()
            && self
                .frame_index
                .saturating_sub(self.last_watched_poll_frame)
                >= 15
        {
            self.last_watched_poll_frame = self.frame_index;
            if let Err(reason) = self.poll_asset_watcher() {
                let message = format!("Watched assets pending retry: {reason}");
                self.mode_status.clone_from(&message);
                self.watch_delivery.frame_error = Some(message);
            } else if let Some(previous) = self.watch_delivery.frame_error.take()
                && self.mode_status == previous
            {
                self.mode_status = "Watched assets up to date".into();
            }
        }
    }
}
