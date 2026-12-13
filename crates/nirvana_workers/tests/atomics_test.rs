//! Multi-threaded integration tests for `nirvana_workers::atomics` (`SharedArrayBuffer` + ES2017+ `Atomics`).
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use nirvana_workers::{
    AtomicByteBuffer, AtomicElementKind, AtomicValue, AtomicsError, SharedBarrier,
    SharedI32Queue, SharedLatch, SharedMemoryConfig, SharedMemoryHub, SharedMutex, SharedOnce,
    SharedRingBuffer, SharedRwLock, SharedSemaphore, SharedSeqLock, WaitAsyncResult, WaitResult,
    WaitableI32Cell, WaitableI64Cell, js_notify_count, js_number_to_atomic_value,
    js_timeout_to_duration, js_to_int8, js_to_int32, js_to_uint32,
};

#[test]
fn test_all_rmw_operations_across_all_integer_widths() {
    let hub = SharedMemoryHub::new();
    let buf = hub.create_buffer("https://example.com", 64).unwrap();

    // Int8 wraparound
    let i8v = hub.view(buf, AtomicElementKind::Int8, 0, Some(4)).unwrap();
    assert_eq!(i8v.store(0, AtomicValue::I8(120)).unwrap(), AtomicValue::I8(120));
    assert_eq!(i8v.add(0, AtomicValue::I8(20)).unwrap(), AtomicValue::I8(120));
    assert_eq!(i8v.load(0).unwrap(), AtomicValue::I8(-116)); // 140i8 wraps to -116
    assert_eq!(i8v.sub(0, AtomicValue::I8(20)).unwrap(), AtomicValue::I8(-116));
    assert_eq!(i8v.load(0).unwrap(), AtomicValue::I8(120));
    assert_eq!(i8v.and(0, AtomicValue::I8(0x0F)).unwrap(), AtomicValue::I8(120));
    assert_eq!(i8v.load(0).unwrap(), AtomicValue::I8(0x08));
    assert_eq!(i8v.or(0, AtomicValue::I8(0x05)).unwrap(), AtomicValue::I8(0x08));
    assert_eq!(i8v.load(0).unwrap(), AtomicValue::I8(0x0D));
    assert_eq!(i8v.xor(0, AtomicValue::I8(0x0F)).unwrap(), AtomicValue::I8(0x0D));
    assert_eq!(i8v.load(0).unwrap(), AtomicValue::I8(0x02));
    assert_eq!(i8v.exchange(0, AtomicValue::I8(42)).unwrap(), AtomicValue::I8(0x02));
    assert_eq!(
        i8v.compare_exchange(0, AtomicValue::I8(99), AtomicValue::I8(7)).unwrap(),
        AtomicValue::I8(42)
    );
    assert_eq!(
        i8v.compare_exchange(0, AtomicValue::I8(42), AtomicValue::I8(7)).unwrap(),
        AtomicValue::I8(42)
    );
    assert_eq!(i8v.load(0).unwrap(), AtomicValue::I8(7));

    // Uint8
    let u8v = hub.view(buf, AtomicElementKind::Uint8, 4, Some(4)).unwrap();
    u8v.store(0, AtomicValue::U8(250)).unwrap();
    assert_eq!(u8v.add(0, AtomicValue::U8(10)).unwrap(), AtomicValue::U8(250));
    assert_eq!(u8v.load(0).unwrap(), AtomicValue::U8(4));

    // Int16 / Uint16
    let i16v = hub.view(buf, AtomicElementKind::Int16, 8, Some(2)).unwrap();
    i16v.store(0, AtomicValue::I16(32_760)).unwrap();
    assert_eq!(i16v.add(0, AtomicValue::I16(16)).unwrap(), AtomicValue::I16(32_760));
    assert_eq!(i16v.load(0).unwrap(), AtomicValue::I16(-32_760));

    let u16v = hub.view(buf, AtomicElementKind::Uint16, 12, Some(2)).unwrap();
    u16v.store(1, AtomicValue::U16(0xFF00)).unwrap();
    assert_eq!(u16v.xor(1, AtomicValue::U16(0x0FF0)).unwrap(), AtomicValue::U16(0xFF00));
    assert_eq!(u16v.load(1).unwrap(), AtomicValue::U16(0xF0F0));

    // Int32 / Uint32
    let i32v = hub.view(buf, AtomicElementKind::Int32, 16, Some(2)).unwrap();
    i32v.store_i32(0, -10).unwrap();
    assert_eq!(i32v.add(0, AtomicValue::I32(25)).unwrap(), AtomicValue::I32(-10));
    assert_eq!(i32v.load_i32(0).unwrap(), 15);

    let u32v = hub.view(buf, AtomicElementKind::Uint32, 24, Some(2)).unwrap();
    u32v.store(0, AtomicValue::U32(u32::MAX - 2)).unwrap();
    assert_eq!(u32v.add(0, AtomicValue::U32(5)).unwrap(), AtomicValue::U32(u32::MAX - 2));
    assert_eq!(u32v.load(0).unwrap(), AtomicValue::U32(2));

    // BigInt64 / BigUint64
    let i64v = hub.view(buf, AtomicElementKind::BigInt64, 32, Some(2)).unwrap();
    i64v.store_i64(0, 1_000_000_000_000).unwrap();
    assert_eq!(
        i64v.sub(0, AtomicValue::I64(2_000_000_000_000)).unwrap(),
        AtomicValue::I64(1_000_000_000_000)
    );
    assert_eq!(i64v.load_i64(0).unwrap(), -1_000_000_000_000);
    assert_eq!(
        i64v.compare_exchange(
            0,
            AtomicValue::I64(-1_000_000_000_000),
            AtomicValue::I64(9_876_543_210)
        )
        .unwrap(),
        AtomicValue::I64(-1_000_000_000_000)
    );
    assert_eq!(i64v.load_i64(0).unwrap(), 9_876_543_210);

    let u64v = hub.view(buf, AtomicElementKind::BigUint64, 48, Some(2)).unwrap();
    u64v.store(0, AtomicValue::U64(0xDEAD_BEEF_CAFE_BABE)).unwrap();
    assert_eq!(
        u64v.and(0, AtomicValue::U64(0xFFFF_0000_FFFF_0000)).unwrap(),
        AtomicValue::U64(0xDEAD_BEEF_CAFE_BABE)
    );
    assert_eq!(u64v.load(0).unwrap(), AtomicValue::U64(0xDEAD_0000_CAFE_0000));

    assert!(SharedMemoryHub::is_lock_free(1));
    assert!(SharedMemoryHub::is_lock_free(2));
    assert!(SharedMemoryHub::is_lock_free(4));
    assert!(SharedMemoryHub::is_lock_free(8));
    assert!(!SharedMemoryHub::is_lock_free(3));
    assert!(!SharedMemoryHub::is_lock_free(16));
}

#[test]
fn test_overlapping_views_little_endian_coherence() {
    let hub = SharedMemoryHub::new();
    let buf = hub.create_buffer("https://coherence.test", 16).unwrap();

    let u8v = hub.view(buf, AtomicElementKind::Uint8, 0, Some(8)).unwrap();
    let u32v = hub.view(buf, AtomicElementKind::Uint32, 0, Some(2)).unwrap();
    let u64v = hub.view(buf, AtomicElementKind::BigUint64, 0, Some(1)).unwrap();

    u64v.store(0, AtomicValue::U64(0x0807_0605_0403_0201)).unwrap();
    assert_eq!(u32v.load(0).unwrap(), AtomicValue::U32(0x0403_0201));
    assert_eq!(u32v.load(1).unwrap(), AtomicValue::U32(0x0807_0605));
    for i in 0..8 {
        assert_eq!(u8v.load(i).unwrap(), AtomicValue::U8((i + 1) as u8));
    }

    // Mutate a single byte via Uint8Array and verify BigUint64Array observes it atomically.
    u8v.store(3, AtomicValue::U8(0xAA)).unwrap();
    assert_eq!(u32v.load(0).unwrap(), AtomicValue::U32(0xAA03_0201));
    assert_eq!(u64v.load(0).unwrap(), AtomicValue::U64(0x0807_0605_AA03_0201));
}

#[test]
fn test_wait_notify_fifo_and_timeouts() {
    let hub = SharedMemoryHub::new();
    let buf = hub.create_buffer("https://wait.test", 16).unwrap();
    let view = hub.view(buf, AtomicElementKind::Int32, 0, Some(4)).unwrap();

    // NotEqual immediately
    view.store_i32(0, 7).unwrap();
    assert_eq!(view.wait_i32(0, 0, None, true).unwrap(), WaitResult::NotEqual);

    // Non-blocking agent rejected
    assert!(matches!(
        view.wait_i32(0, 7, None, false),
        Err(AtomicsError::NotAllowedError(_))
    ));

    // Zero timeout -> TimedOut
    assert_eq!(view.wait_i32(0, 7, Some(Duration::ZERO), true).unwrap(), WaitResult::TimedOut);

    // Non-zero timeout -> TimedOut
    assert_eq!(
        view.wait_i32(0, 7, Some(Duration::from_millis(15)), true).unwrap(),
        WaitResult::TimedOut
    );

    // Strict FIFO wake order across 3 waiters
    view.store_i32(1, 0).unwrap();
    let wake_order = Arc::new(Mutex::new(Vec::new()));
    let mut handles = Vec::new();
    for waiter_id in 1..=3usize {
        let v = view.clone();
        let order = Arc::clone(&wake_order);
        handles.push(thread::spawn(move || {
            let res = v.wait_i32(1, 0, Some(Duration::from_secs(5)), true).unwrap();
            assert_eq!(res, WaitResult::Ok);
            order.lock().unwrap().push(waiter_id);
        }));
        // Wait until this thread is registered in the waiter queue so FIFO order is deterministic.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while hub.waiter_count(&view, 1).unwrap() < waiter_id {
            assert!(std::time::Instant::now() < deadline, "waiter did not enqueue in time");
            thread::sleep(Duration::from_millis(1));
        }
    }

    assert_eq!(hub.waiter_count(&view, 1).unwrap(), 3);
    // Wake one at a time
    for expected_id in 1..=3usize {
        let woken = view.notify(1, Some(1)).unwrap();
        assert_eq!(woken, 1);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while wake_order.lock().unwrap().len() < expected_id {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(*wake_order.lock().unwrap(), vec![1, 2, 3]);
}

#[test]
fn test_wait_async_immediate_notify_and_timeout() {
    let hub = SharedMemoryHub::new();
    let buf = hub.create_buffer("https://async.test", 16).unwrap();
    let i64v = hub.view(buf, AtomicElementKind::BigInt64, 0, Some(2)).unwrap();

    i64v.store_i64(0, 100).unwrap();
    // Immediate not-equal
    let res = i64v.wait_async_i64(0, 99, None).unwrap();
    assert_eq!(res.immediate(), Some(WaitResult::NotEqual));

    // Immediate timed-out on zero duration
    let res = i64v.wait_async_i64(0, 100, Some(Duration::ZERO)).unwrap();
    assert_eq!(res.immediate(), Some(WaitResult::TimedOut));

    // Pending -> notified from another thread
    let handle = match i64v.wait_async_i64(0, 100, Some(Duration::from_secs(5))).unwrap() {
        WaitAsyncResult::Pending(h) => h,
        other => panic!("expected pending async wait, got {other:?}"),
    };
    assert_eq!(handle.try_poll(), None);

    let notifier_view = i64v.clone();
    let t = thread::spawn(move || {
        thread::sleep(Duration::from_millis(10));
        notifier_view.store_i64(0, 101).unwrap();
        notifier_view.notify(0, Some(1)).unwrap()
    });
    assert_eq!(handle.wait_blocking(Some(Duration::from_secs(2))), Some(WaitResult::Ok));
    assert_eq!(t.join().unwrap(), 1);

    // Pending -> timeout expiration
    let handle2 = match i64v.wait_async_i64(0, 101, Some(Duration::from_millis(20))).unwrap() {
        WaitAsyncResult::Pending(h) => h,
        other => panic!("expected pending async wait, got {other:?}"),
    };
    assert_eq!(handle2.wait_blocking(Some(Duration::from_secs(2))), Some(WaitResult::TimedOut));
    assert_eq!(hub.waiter_count(&i64v, 0).unwrap(), 0);
}

#[test]
fn test_multithreaded_producer_consumer_ring_and_queue() {
    let hub = SharedMemoryHub::new();

    // 1. Byte stream SharedRingBuffer producer/consumer across OS threads
    let ring = SharedRingBuffer::create(&hub, "https://ring.test", 64).unwrap();
    let ring_id = ring.buffer_id();
    let total_bytes = 4096usize;
    let payload: Vec<u8> = (0..total_bytes).map(|i| (i.wrapping_mul(31) & 0xFF) as u8).collect();
    let expected = payload.clone();

    let hub_c = hub.clone();
    let consumer = thread::spawn(move || {
        let r = SharedRingBuffer::attach(&hub_c, ring_id).unwrap();
        let mut received = Vec::with_capacity(total_bytes);
        let mut chunk = [0u8; 37];
        loop {
            let n = r.read_blocking(&mut chunk, Some(Duration::from_secs(5))).unwrap();
            if n == 0 {
                break;
            }
            received.extend_from_slice(&chunk[..n]);
        }
        received
    });

    let mut sent = 0;
    while sent < payload.len() {
        let end = (sent + 53).min(payload.len());
        let n = ring.write_blocking(&payload[sent..end], Some(Duration::from_secs(5))).unwrap();
        assert!(n > 0);
        sent += n;
    }
    ring.close().unwrap();
    let received = consumer.join().unwrap();
    assert_eq!(received, expected);

    // 2. MPMC SharedI32Queue: 4 producers x 250 items, 4 consumers
    let queue = SharedI32Queue::create(&hub, "https://mpmc.test", 16).unwrap();
    let qid = queue.buffer_id();
    let mut producers = Vec::new();
    for p in 0..4i32 {
        let h = hub.clone();
        producers.push(thread::spawn(move || {
            let q = SharedI32Queue::attach(&h, qid).unwrap();
            for i in 0..250i32 {
                assert!(q.push(p * 1000 + i).unwrap());
            }
        }));
    }

    let sum = Arc::new(AtomicUsize::new(0));
    let count = Arc::new(AtomicUsize::new(0));
    let mut consumers = Vec::new();
    for _ in 0..4 {
        let h = hub.clone();
        let s = Arc::clone(&sum);
        let c = Arc::clone(&count);
        consumers.push(thread::spawn(move || {
            let q = SharedI32Queue::attach(&h, qid).unwrap();
            while let Some(v) = q.pop().unwrap() {
                s.fetch_add(v as usize, Ordering::Relaxed);
                c.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }

    for p in producers {
        p.join().unwrap();
    }
    queue.close().unwrap();
    for c in consumers {
        c.join().unwrap();
    }
    assert_eq!(count.load(Ordering::SeqCst), 1000);
    let expected_sum: usize = (0..4usize)
        .flat_map(|p| (0..250usize).map(move |i| p * 1000 + i))
        .sum();
    assert_eq!(sum.load(Ordering::SeqCst), expected_sum);
}

#[test]
fn test_shared_mutex_barrier_rwlock_semaphore_latch_once_seqlock() {
    let hub = SharedMemoryHub::new();
    let buf = hub.create_buffer("https://sync.test", 128).unwrap();
    let view = hub.view(buf, AtomicElementKind::Int32, 0, Some(32)).unwrap();

    // SharedMutex: 6 threads incrementing a shared counter 200 times each
    let mutex = SharedMutex::new(view.clone(), 0).unwrap();
    let counter_slot = 1usize;
    let mut handles = Vec::new();
    for _ in 0..6 {
        let m = mutex.clone();
        let v = view.clone();
        handles.push(thread::spawn(move || {
            for _ in 0..200 {
                m.lock().unwrap();
                let cur = v.load_i32(counter_slot).unwrap();
                v.store_i32(counter_slot, cur + 1).unwrap();
                m.unlock().unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(view.load_i32(counter_slot).unwrap(), 1200);

    // SharedBarrier: 4 threads x 5 rounds
    let barrier = SharedBarrier::new(view.clone(), 4, 4).unwrap();
    let leaders = Arc::new(AtomicUsize::new(0));
    let mut b_handles = Vec::new();
    for _ in 0..4 {
        let b = barrier.clone();
        let l = Arc::clone(&leaders);
        b_handles.push(thread::spawn(move || {
            for _ in 0..5 {
                if b.wait().unwrap() {
                    l.fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }
    for h in b_handles {
        h.join().unwrap();
    }
    assert_eq!(leaders.load(Ordering::SeqCst), 5);

    // SharedRwLock + SharedSemaphore + SharedLatch + SharedOnce
    let rw = SharedRwLock::new(view.clone(), 8).unwrap();
    rw.write_lock().unwrap();
    view.store_i32(10, 777).unwrap();
    rw.write_unlock().unwrap();
    rw.read_lock().unwrap();
    assert_eq!(view.load_i32(10).unwrap(), 777);
    rw.read_unlock().unwrap();

    let sem = SharedSemaphore::new(view.clone(), 12, 2, 2).unwrap();
    assert!(sem.try_acquire().unwrap());
    assert!(sem.try_acquire().unwrap());
    assert!(!sem.try_acquire().unwrap());
    assert_eq!(sem.release(1).unwrap(), 1);
    assert!(sem.acquire(Some(Duration::from_millis(50))).unwrap());

    let latch = SharedLatch::new(view.clone(), 14, 2).unwrap();
    let l2 = latch.clone();
    let t = thread::spawn(move || {
        l2.count_down().unwrap();
        l2.count_down().unwrap();
    });
    assert!(latch.wait(Some(Duration::from_secs(2))).unwrap());
    t.join().unwrap();

    let once = SharedOnce::new(view.clone(), 16).unwrap();
    let runs = Arc::new(AtomicUsize::new(0));
    let mut o_handles = Vec::new();
    for _ in 0..4 {
        let o = once.clone();
        let r = Arc::clone(&runs);
        o_handles.push(thread::spawn(move || {
            let _ = o.call_once(|| {
                r.fetch_add(1, Ordering::SeqCst);
            });
        }));
    }
    for h in o_handles {
        h.join().unwrap();
    }
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(once.is_completed().unwrap());

    // SharedSeqLock
    let seqlock = SharedSeqLock::create(&hub, "https://sync.test", 16).unwrap();
    seqlock.write(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]).unwrap();
    assert_eq!(
        seqlock.read_consistent().unwrap(),
        vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]
    );
}

#[test]
fn test_growable_sab_quotas_and_js_coercion_helpers() {
    let hub = SharedMemoryHub::with_config(SharedMemoryConfig {
        max_buffer_bytes: 1024,
        max_total_bytes: 2048,
        max_buffers: 4,
    });

    // Growable SharedArrayBuffer with length-tracking view
    let gbuf = hub.create_growable_buffer("https://grow.test", 16, 64).unwrap();
    let view = hub.view(gbuf, AtomicElementKind::Int32, 0, None).unwrap();
    assert!(view.is_length_tracking());
    assert_eq!(view.len().unwrap(), 4);
    assert!(matches!(view.load(4), Err(AtomicsError::RangeError(_))));

    assert_eq!(hub.grow(gbuf, 32).unwrap(), 16);
    assert_eq!(view.len().unwrap(), 8);
    view.store_i32(7, 42).unwrap();
    assert_eq!(view.load_i32(7).unwrap(), 42);

    // Cannot shrink or exceed maxByteLength
    assert!(matches!(hub.grow(gbuf, 24), Err(AtomicsError::RangeError(_))));
    assert!(matches!(hub.grow(gbuf, 128), Err(AtomicsError::RangeError(_))));

    // Quota rejection
    assert!(matches!(
        hub.create_buffer("https://grow.test", 2048),
        Err(AtomicsError::ResourceExhausted(_))
    ));

    // Standalone AtomicByteBuffer + WaitableI32Cell + WaitableI64Cell
    let bb = AtomicByteBuffer::new(8);
    bb.store(2, 10).unwrap();
    assert_eq!(bb.fetch_add(2, 5).unwrap(), 10);
    assert_eq!(bb.load(2).unwrap(), 15);

    let c32 = WaitableI32Cell::new(5);
    assert_eq!(c32.wait(4, None), WaitResult::NotEqual);
    assert_eq!(c32.wait(5, Some(Duration::ZERO)), WaitResult::TimedOut);

    let c64 = WaitableI64Cell::new(99);
    assert_eq!(c64.wait(100, None), WaitResult::NotEqual);

    // JS coercion helpers
    assert_eq!(js_to_int32(-1.9), -1);
    assert_eq!(js_to_uint32(-1.0), u32::MAX);
    assert_eq!(js_to_int8(128.0), -128);
    assert_eq!(js_timeout_to_duration(Some(f64::NAN)), None);
    assert_eq!(js_timeout_to_duration(Some(-5.0)), Some(Duration::ZERO));
    assert_eq!(js_notify_count(Some(f64::INFINITY)), None);
    assert_eq!(js_notify_count(Some(-3.0)), Some(0));
    assert_eq!(
        js_number_to_atomic_value(AtomicElementKind::Uint8, 257.0).unwrap(),
        AtomicValue::U8(1)
    );
}
