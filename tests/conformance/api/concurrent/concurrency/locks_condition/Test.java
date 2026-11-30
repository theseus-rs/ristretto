import java.util.concurrent.locks.*;
public class Test {
    public static void main(String[] args) throws Exception {
        final ReentrantLock lock = new ReentrantLock();
        final Condition ready = lock.newCondition();
        final boolean[] flag = new boolean[1];
        Thread t = new Thread(new Runnable() {
            public void run() {
                lock.lock();
                try { flag[0] = true; ready.signal(); } finally { lock.unlock(); }
            }
        });
        lock.lock();
        try {
            lock.lock();
            try { if (lock.getHoldCount() != 2) throw new AssertionError("reentrant"); } finally { lock.unlock(); }
            t.start();
            while (!flag[0]) ready.await();
        } finally { lock.unlock(); }
        t.join();
        ReentrantReadWriteLock rwl = new ReentrantReadWriteLock();
        rwl.readLock().lock();
        if (rwl.writeLock().tryLock()) throw new AssertionError("write acquired during read");
        rwl.readLock().unlock();
        if (!rwl.writeLock().tryLock()) throw new AssertionError("write lock failed");
        rwl.writeLock().unlock();
        System.out.println("API.CONCURRENT.LOCKS_CONDITION passed");
    }
}
