use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

static ABORTS: OnceLock<Mutex<HashMap<u64, Arc<AtomicBool>>>> = OnceLock::new();
static CLAIMED: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();

fn map() -> &'static Mutex<HashMap<u64, Arc<AtomicBool>>> {
    ABORTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn claimed() -> &'static Mutex<HashSet<u64>> {
    CLAIMED.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn register(id: u64) -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    map()
        .lock()
        .unwrap()
        .insert(id, flag.clone());
    flag
}

pub fn abort(id: u64) {
    if let Some(flag) = map().lock().unwrap().get(&id) {
        flag.store(true, Ordering::SeqCst);
    }
}

pub fn is_active(id: u64) -> bool {
    map().lock().unwrap().contains_key(&id)
}

pub fn remove(id: u64) {
    map().lock().unwrap().remove(&id);
}

/// Guard that holds a claim on a job id while a download is being started.
/// Prevents two threads (e.g. concurrent run-queue passes) from starting the
/// same job. Released automatically when the guard is dropped.
pub struct Claim(u64);

impl Drop for Claim {
    fn drop(&mut self) {
        claimed().lock().unwrap().remove(&self.0);
    }
}

pub fn claim(id: u64) -> Option<Claim> {
    if claimed().lock().unwrap().insert(id) {
        Some(Claim(id))
    } else {
        None
    }
}
