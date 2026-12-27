use super::*;
use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
static GROUPS: LazyLock<Mutex<HashMap<String, Weak<Group>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
pub struct Group {
    key: String,
    cap: usize,
    slots: Arc<Semaphore>,
    users: AtomicUsize,
    peak: AtomicUsize,
    requests: AtomicUsize,
    target: AtomicUsize,
}
impl Drop for Group {
    fn drop(&mut self) {
        let mut groups = GROUPS.lock().unwrap();
        if groups
            .get(&self.key)
            .is_some_and(|g| std::ptr::eq(g.as_ptr(), self))
        {
            groups.remove(&self.key);
        }
        if self.requests.load(Relaxed) > 1 {
            eprintln!(
                "file scheduler clients={} peak={} cap={} target={}",
                self.requests.load(Relaxed),
                self.peak.load(Relaxed),
                self.cap,
                self.target.load(Relaxed)
            );
        }
    }
}
pub struct Client(pub Arc<Group>);
impl Drop for Client {
    fn drop(&mut self) {
        self.0.users.fetch_sub(1, Relaxed);
    }
}
pub fn join(url: &Url) -> Client {
    // Share capacity only. Query credentials and response data stay with each request.
    let key = format!("{}{}", url.host_str().unwrap_or(""), url.path());
    let mut groups = GROUPS.lock().unwrap();
    let group = groups.get(&key).and_then(Weak::upgrade).unwrap_or_else(|| {
        let cap = segments::setting("SG_SEGMENT_PARALLELISM", 10);
        let g = Arc::new(Group {
            key: key.clone(),
            cap,
            slots: Arc::new(Semaphore::new(cap)),
            users: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            requests: AtomicUsize::new(0),
            target: AtomicUsize::new(cap),
        });
        groups.insert(key, Arc::downgrade(&g));
        g
    });
    group.users.fetch_add(1, Relaxed);
    group.requests.fetch_add(1, Relaxed);
    Client(group)
}
pub struct Slot {
    _permit: OwnedSemaphorePermit,
    _group: Arc<Group>,
}
impl Group {
    fn hold(self: &Arc<Self>, permit: OwnedSemaphorePermit) -> Arc<Slot> {
        self.peak
            .fetch_max(self.cap - self.slots.available_permits(), Relaxed);
        Arc::new(Slot {
            _permit: permit,
            _group: self.clone(),
        })
    }
    pub async fn acquire(self: &Arc<Self>) -> Arc<Slot> {
        self.hold(
            self.slots
                .clone()
                .acquire_owned()
                .await
                .expect("scheduler stays open"),
        )
    }
    pub fn spare(self: &Arc<Self>) -> Option<Arc<Slot>> {
        if self.cap - self.slots.available_permits() >= self.target.load(Relaxed) {
            return None;
        }
        Some(self.hold(self.slots.clone().try_acquire_owned().ok()?))
    }
    pub fn share(&self) -> usize {
        (self.target.load(Relaxed) / self.users.load(Relaxed).max(1)).max(1)
    }
    pub fn feedback(&self, slow: bool) {
        let _ = self.target.fetch_update(Relaxed, Relaxed, |n| {
            Some(if slow {
                n.saturating_sub(1).max(self.cap.min(2))
            } else {
                (n + 1).min(self.cap)
            })
        });
    }
}
#[tokio::test]
async fn coordinated_ranges() {
    let u = Url::parse("https://example.org/object?a=1").unwrap();
    let first = join(&u);
    let second = join(&u.join("?a=2").unwrap());
    assert!(Arc::ptr_eq(&first.0, &second.0));
    assert!(!Arc::ptr_eq(&first.0, &join(&u.join("/other").unwrap()).0));
    let cap = first.0.cap;
    assert_eq!(first.0.share(), (cap / 2).max(1));
    let mut held = Vec::new();
    for _ in 0..cap {
        held.push(first.0.acquire().await);
    }
    assert!(second.0.spare().is_none());
    held.pop();
    let slot = second.0.acquire().await;
    drop(second);
    assert_eq!(first.0.share(), cap);
    first.0.feedback(true);
    assert_eq!(first.0.share(), cap.saturating_sub(1).max(cap.min(2)));
    drop((first, slot, held));
    assert!(!GROUPS.lock().unwrap().contains_key("example.org/object"));
}
