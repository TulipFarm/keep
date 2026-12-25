use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, spawn};
use std::time::{Duration, Instant};

use keep_providers::Lane::{self, Bulk, Interactive};
use keep_providers::lane::Pool;

const WAIT: Duration = Duration::from_secs(10);

type Order = Arc<Mutex<Vec<(Lane, usize)>>>;

fn queue(pool: &Arc<Pool<usize>>, order: &Order, lane: Lane, n: usize) -> JoinHandle<()> {
    let already = pool.waiting(lane);
    let (p, order) = (pool.clone(), order.clone());
    let handle = spawn(move || {
        let _item = p.take(lane);
        order.lock().unwrap().push((lane, n));
    });
    let end = Instant::now() + WAIT;
    while pool.waiting(lane) == already {
        assert!(Instant::now() < end, "{lane:?} {n} never queued");
        std::thread::sleep(Duration::from_millis(1));
    }
    handle
}

fn finish(handles: Vec<JoinHandle<()>>) {
    let (tx, done): (_, Receiver<()>) = channel();
    spawn(move || {
        for h in handles {
            h.join().unwrap();
        }
        tx.send(()).unwrap();
    });
    done.recv_timeout(WAIT).expect("a waiter was never served");
}

#[test]
fn searches_overtake_waiting_bulk_work_which_still_gets_every_fifth_turn() {
    let pool = Arc::new(Pool::new(vec![0]));
    let order = Order::default();
    let held = pool.take(Bulk);
    let mut waiting: Vec<_> = (0..3).map(|n| queue(&pool, &order, Bulk, n)).collect();
    waiting.extend((0..10).map(|n| queue(&pool, &order, Interactive, n)));
    drop(held);
    finish(waiting);
    let mut expected: Vec<(Lane, usize)> = Vec::new();
    expected.extend((0..4).map(|n| (Interactive, n)));
    expected.push((Bulk, 0));
    expected.extend((4..8).map(|n| (Interactive, n)));
    expected.push((Bulk, 1));
    expected.extend((8..10).map(|n| (Interactive, n)));
    expected.push((Bulk, 2));
    assert_eq!(*order.lock().unwrap(), expected);
}

#[test]
fn a_panic_returns_the_item_and_wakes_the_next_waiter() {
    let pool = Arc::new(Pool::new(vec![7]));
    let p = pool.clone();
    let died = spawn(move || {
        let _item = p.take(Interactive);
        panic!("expected in this test");
    });
    assert!(died.join().is_err());
    let order = Order::default();
    let held = pool.take(Interactive);
    assert_eq!(*held, 7);
    let next = queue(&pool, &order, Bulk, 0);
    drop(held);
    finish(vec![next]);
}

#[test]
fn every_item_is_lent_once_and_no_waiter_is_lost() {
    let pool = Arc::new(Pool::new(vec![0, 1, 2]));
    let lent = Arc::new(Mutex::new([false; 3]));
    let workers = (0..24)
        .map(|n| {
            let (pool, lent) = (pool.clone(), lent.clone());
            spawn(move || {
                let lane = if n % 3 == 0 { Interactive } else { Bulk };
                for _ in 0..500 {
                    let item = pool.take(lane);
                    assert!(!std::mem::replace(&mut lent.lock().unwrap()[*item], true));
                    std::thread::yield_now();
                    lent.lock().unwrap()[*item] = false;
                }
            })
        })
        .collect();
    finish(workers);
}
