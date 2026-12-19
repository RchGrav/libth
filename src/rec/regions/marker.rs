//! An application boundary preserves the current title and mode.
use crate::Result;

impl super::super::recorder::Recorder {
    pub(crate) fn marker(&mut self, now: u64, mark: &[u8]) -> Result<()> {
        let old = self.frame().extra.clone();
        let single = !self.changing();
        if single {
            self.begin_change();
        }
        self.extra(now, mark)?;
        self.extra(now, &old)?;
        if single {
            self.try_end_change()?;
        }
        Ok(())
    }
}
