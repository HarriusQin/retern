#[derive(Clone, Copy, Debug, PartialEq)]
enum Sampling {
    Off,
    Warm,
    Feedback,
    Retry,
}
struct Sampler {
    mode: Sampling,
    next: u64,
    warm_left: u8,
    spacing: u64,
}
impl Sampler {
    fn new(mode: Sampling) -> Self {
        Self {
            mode,
            next: 0,
            warm_left: 2,
            spacing: 4,
        }
    }
    fn request(&mut self, seq: u64, rejects: u8, gaps: usize, slow: bool) -> bool {
        if !slow || gaps == 0 {
            return false;
        }
        match self.mode {
            Sampling::Warm if gaps <= 2 && self.warm_left > 0 => {
                self.warm_left -= 1;
                true
            }
            Sampling::Feedback | Sampling::Retry
                if seq >= self.next && (rejects & 15).count_ones() >= 2 =>
            {
                if self.mode == Sampling::Retry {
                    self.next = seq + self.spacing;
                    self.spacing = (self.spacing * 2).min(32);
                } else {
                    self.next = seq + 16;
                }
                true
            }
            _ => false,
        }
    }
}
