import java.util.concurrent.locks.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        // ReentrantReadWriteLock downgrade (write -> read -> release write -> release read)
        ReentrantReadWriteLock rw = new ReentrantReadWriteLock(true);
        rw.writeLock().lock();
        Checks.assertTrue(rw.isWriteLockedByCurrentThread(), "write locked");
        rw.readLock().lock();
        rw.writeLock().unlock();
        Checks.assertFalse(rw.isWriteLocked(), "downgraded to read lock");
        Checks.assertEquals(rw.getReadHoldCount(), 1, "read hold count 1");
        rw.readLock().unlock();

        // StampedLock optimistic read + write invalidation + conversion
        StampedLock sl = new StampedLock();
        long opt = sl.tryOptimisticRead();
        Checks.assertTrue(opt != 0L && sl.validate(opt), "optimistic read valid");
        long ws = sl.writeLock();
        Checks.assertFalse(sl.validate(opt), "optimistic read invalidated by writeLock");
        long rs = sl.tryConvertToReadLock(ws);
        Checks.assertTrue(rs != 0L, "write -> read conversion");
        long ws2 = sl.tryConvertToWriteLock(rs);
        Checks.assertTrue(ws2 != 0L, "read -> write conversion when sole reader");
        sl.unlockWrite(ws2);

        System.out.println("API.CONCURRENT.STAMPED_AND_RW_LOCKS passed");
    }
}
