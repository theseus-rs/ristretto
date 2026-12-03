import support.Checks;

public class Test {
    static class Base {
        synchronized void instanceSync() {
            Checks.assertTrue(Thread.holdsLock(this), "instance synchronized method locks 'this'");
            Checks.assertFalse(Thread.holdsLock(Base.class), "instance method does not lock Base.class");
            Checks.assertFalse(Thread.holdsLock(getClass()), "instance method does not lock runtime class");
        }

        static synchronized void staticBaseSync() {
            Checks.assertTrue(Thread.holdsLock(Base.class), "static synchronized method locks Base.class");
            Checks.assertFalse(Thread.holdsLock(Sub.class), "static Base method does not lock Sub.class");
        }

        synchronized void overridableSync() {
            Checks.assertTrue(Thread.holdsLock(this), "Base.overridableSync holds lock");
        }
    }

    static class Sub extends Base {
        static synchronized void staticSubSync() {
            Checks.assertTrue(Thread.holdsLock(Sub.class), "static Sub method locks Sub.class");
            Checks.assertFalse(Thread.holdsLock(Base.class), "static Sub method does not lock Base.class");
        }

        @Override
        void overridableSync() {
            // JLS 8.4.3.6 / 17.1: synchronized modifier is NOT inherited by overriding method
            Checks.assertFalse(Thread.holdsLock(this), "non-synchronized override does not hold lock");
            super.overridableSync();
            Checks.assertFalse(Thread.holdsLock(this), "lock released after super.overridableSync()");
        }
    }

    public static void main(String[] args) {
        Checks.assertThrows(NullPointerException.class, () -> Thread.holdsLock(null),
            "Thread.holdsLock(null) throws NPE");

        Base base = new Base();
        Checks.assertFalse(Thread.holdsLock(base), "not held before call");
        base.instanceSync();
        Checks.assertFalse(Thread.holdsLock(base), "released after instanceSync");

        // Instance synchronized method and synchronized (this) share the exact same monitor
        synchronized (base) {
            Checks.assertTrue(Thread.holdsLock(base), "synchronized(base) holds lock");
            base.instanceSync();
            Checks.assertTrue(Thread.holdsLock(base), "still held after nested instanceSync");
        }
        Checks.assertFalse(Thread.holdsLock(base), "released after synchronized(base)");

        // Static synchronized method and synchronized (Class) share the exact same monitor
        synchronized (Base.class) {
            Checks.assertTrue(Thread.holdsLock(Base.class), "synchronized(Base.class) holds lock");
            Base.staticBaseSync();
            Checks.assertTrue(Thread.holdsLock(Base.class), "still held after nested staticBaseSync");
        }
        Checks.assertFalse(Thread.holdsLock(Base.class), "released after synchronized(Base.class)");

        Sub sub = new Sub();
        Sub.staticSubSync();
        Checks.assertFalse(Thread.holdsLock(Sub.class), "released after staticSubSync");
        sub.instanceSync();
        Checks.assertFalse(Thread.holdsLock(sub), "released after inherited instanceSync");
        sub.overridableSync();

        System.out.println("JLS.17.1.SYNC_METHOD_AND_CLASS_MONITORS passed");
    }
}
