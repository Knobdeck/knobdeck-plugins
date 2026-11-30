//! The USB side, behind a trait: what the plugin needs from a deck device and nothing about how
//! it is spoken to. The real device (HID) implements [`Device`]; [`fake::Fake`] is the in-memory
//! one the tests use.

/// What the user did on the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    KeyDown(usize),
    KeyUp(usize),
    /// Dial `.0` turned `.1` ticks (negative = counter-clockwise).
    DialTurn(usize, i32),
    DialPress(usize),
    /// The display strip was tapped over section `.0`.
    StripTap(usize),
}

/// The device went away.
#[derive(Debug, PartialEq, Eq)]
pub struct Gone;

pub trait Device: Send {
    /// What this model has.
    fn spec(&self) -> crate::spec::Spec;
    /// Stable per physical device: its serial number.
    fn serial(&self) -> String;
    /// Show a JPEG on key `index` (row-major).
    fn set_key(&mut self, index: usize, jpeg: &[u8]) -> Result<(), Gone>;
    /// Show a JPEG on the strip section above dial `index`.
    fn set_section(&mut self, index: usize, jpeg: &[u8]) -> Result<(), Gone>;
    /// Show a JPEG on the whole screen (the background; the keys and sections are drawn after it).
    fn set_screen(&mut self, jpeg: &[u8]) -> Result<(), Gone>;
    fn set_brightness(&mut self, percent: u8) -> Result<(), Gone>;
    /// The next input, waiting up to `timeout`; None = nothing happened.
    fn next_input(&mut self, timeout: std::time::Duration) -> Result<Option<Input>, Gone>;
}

pub mod fake {
    use super::*;
    use std::collections::VecDeque;

    /// An in-memory device: inputs are queued by the test, writes are recorded.
    #[derive(Default)]
    pub struct Fake {
        pub serial: String,
        pub spec: Option<crate::spec::Spec>,
        pub inputs: VecDeque<Input>,
        pub keys: Vec<Option<Vec<u8>>>,
        pub sections: Vec<Option<Vec<u8>>>,
        pub screen: Option<Vec<u8>>,
        pub brightness: Option<u8>,
        pub unplugged: bool,
    }

    impl Fake {
        pub fn new(serial: &str) -> Fake {
            Fake { serial: serial.to_owned(), spec: Some(crate::spec::MODELS[0]), keys: vec![None; 8], sections: vec![None; 4], ..Default::default() }
        }
    }

    impl Device for Fake {
        fn serial(&self) -> String {
            self.serial.clone()
        }
        fn spec(&self) -> crate::spec::Spec {
            self.spec.unwrap_or(crate::spec::MODELS[0])
        }
        fn set_key(&mut self, index: usize, jpeg: &[u8]) -> Result<(), Gone> {
            if self.unplugged {
                return Err(Gone);
            }
            self.keys.get_mut(index).map(|k| *k = Some(jpeg.to_vec())).ok_or(Gone)
        }
        fn set_section(&mut self, index: usize, jpeg: &[u8]) -> Result<(), Gone> {
            if self.unplugged {
                return Err(Gone);
            }
            self.sections.get_mut(index).map(|k| *k = Some(jpeg.to_vec())).ok_or(Gone)
        }
        fn set_screen(&mut self, jpeg: &[u8]) -> Result<(), Gone> {
            if self.unplugged {
                return Err(Gone);
            }
            self.screen = Some(jpeg.to_vec());
            Ok(())
        }
        fn set_brightness(&mut self, percent: u8) -> Result<(), Gone> {
            self.brightness = Some(percent);
            Ok(())
        }
        fn next_input(&mut self, _timeout: std::time::Duration) -> Result<Option<Input>, Gone> {
            if self.unplugged {
                return Err(Gone);
            }
            Ok(self.inputs.pop_front())
        }
    }
}
