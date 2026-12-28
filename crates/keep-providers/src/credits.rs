use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::budget::BudgetExceeded;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CreditUsage {
    pub cap: f64,
    pub reported: f64,
    pub unsettled: f64,
    pub in_flight: f64,
    pub calls: u64,
    pub refused: u64,
    #[serde(default)]
    pub largest_call: f64,
}

impl CreditUsage {
    pub fn charged(&self) -> f64 {
        self.reported + self.unsettled + self.in_flight
    }
}

#[derive(Debug)]
pub struct CreditLedger {
    used: Mutex<CreditUsage>,
}

#[derive(Debug)]
#[must_use = "settle or keep a credit reservation"]
pub struct CreditReservation {
    credits: f64,
}

impl CreditReservation {
    pub fn credits(&self) -> f64 {
        self.credits
    }
}

impl CreditLedger {
    pub fn new(cap: f64) -> Self {
        Self {
            used: Mutex::new(CreditUsage {
                cap,
                ..Default::default()
            }),
        }
    }

    pub fn usage(&self) -> CreditUsage {
        *self.used.lock().expect("credit lock")
    }

    pub fn reserve(&self, credits: f64) -> Result<CreditReservation, BudgetExceeded> {
        let mut u = self.used.lock().expect("credit lock");
        let credits = credits.max(u.largest_call).max(0.0);
        let current = u.charged();
        if u.cap.is_nan() || u.cap <= 0.0 || current + credits > u.cap + 1e-9 {
            u.refused += 1;
            return Err(BudgetExceeded {
                cap: "AI credits",
                used: current,
                requested: credits,
                limit: u.cap,
            });
        }
        u.in_flight += credits;
        u.calls += 1;
        Ok(CreditReservation { credits })
    }

    pub fn settle(&self, r: CreditReservation, reported: f64) {
        let mut u = self.used.lock().expect("credit lock");
        u.in_flight = (u.in_flight - r.credits).max(0.0);
        u.reported += reported.max(0.0);
        u.largest_call = u.largest_call.max(reported);
    }

    pub fn keep(&self, r: CreditReservation) {
        let mut u = self.used.lock().expect("credit lock");
        u.in_flight = (u.in_flight - r.credits).max(0.0);
        u.unsettled += r.credits;
    }

    pub fn release(&self, r: CreditReservation) {
        let mut u = self.used.lock().expect("credit lock");
        u.in_flight = (u.in_flight - r.credits).max(0.0);
        u.calls = u.calls.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_reservations_that_would_cross_the_cap_and_settles_to_reported() {
        let l = CreditLedger::new(10.0);
        let a = l.reserve(4.0).unwrap();
        let b = l.reserve(4.0).unwrap();
        let err = l.reserve(4.0).unwrap_err();
        assert_eq!(err.cap, "AI credits");
        l.settle(a, 1.5);
        l.keep(b);
        let u = l.usage();
        assert_eq!((u.reported, u.unsettled, u.in_flight), (1.5, 4.0, 0.0));
        assert_eq!((u.calls, u.refused), (2, 1));
        l.release(l.reserve(4.0).unwrap());
        assert!(l.reserve(5.0).is_err());
        assert_eq!(l.usage().calls, 2);
    }

    #[test]
    fn reservations_never_fall_below_the_largest_reported_charge() {
        let l = CreditLedger::new(1.0);
        l.settle(l.reserve(0.01).unwrap(), 0.4);
        let r = l.reserve(0.01).unwrap();
        assert_eq!(r.credits(), 0.4);
        assert!(l.reserve(0.01).is_err());
        l.settle(r, 0.4);
        assert!(l.usage().charged() <= 1.0);
    }

    #[test]
    fn a_zero_cap_refuses_everything() {
        assert!(CreditLedger::new(0.0).reserve(0.0).is_err());
    }
}
