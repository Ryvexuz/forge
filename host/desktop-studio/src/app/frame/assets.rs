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
            let _ = self.poll_asset_watcher();
        }
    }
}
