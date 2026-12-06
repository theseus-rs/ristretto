import java.lang.management.ManagementFactory;
import java.util.concurrent.atomic.AtomicInteger;
import javax.management.MBeanServer;
import javax.management.Notification;
import javax.management.NotificationBroadcasterSupport;
import javax.management.NotificationListener;
import javax.management.ObjectName;
import javax.management.openmbean.CompositeDataSupport;
import javax.management.openmbean.CompositeType;
import javax.management.openmbean.OpenType;
import javax.management.openmbean.SimpleType;

public class Test {
    public interface CounterMBean {
        int getValue();
        void increment(int delta);
    }

    public static final class Counter extends NotificationBroadcasterSupport implements CounterMBean {
        private int value;
        @Override public int getValue() { return value; }
        @Override public void increment(int delta) {
            int old = value;
            value += delta;
            sendNotification(new Notification("counter.inc", this, value, old + "->" + value));
        }
    }

    public static void main(String[] args) throws Exception {
        MBeanServer mbs = ManagementFactory.getPlatformMBeanServer();
        ObjectName on = new ObjectName("conformance.mgmt:type=Counter");
        Counter bean = new Counter();
        final AtomicInteger notifCount = new AtomicInteger();
        mbs.registerMBean(bean, on);
        try {
            mbs.addNotificationListener(on, new NotificationListener() {
                @Override
                public void handleNotification(Notification n, Object handback) {
                    notifCount.incrementAndGet();
                }
            }, null, null);
            mbs.invoke(on, "increment", new Object[] { Integer.valueOf(7) }, new String[] { "int" });
            Object val = mbs.getAttribute(on, "Value");
            System.out.println("MBEAN_VAL:" + val + "|NOTIFS:" + notifCount.get());
        } finally {
            mbs.unregisterMBean(on);
        }

        CompositeType ct = new CompositeType(
                "Pair", "Key-Value pair",
                new String[] { "key", "count" },
                new String[] { "Key", "Count" },
                new OpenType<?>[] { SimpleType.STRING, SimpleType.INTEGER });
        CompositeDataSupport cds = new CompositeDataSupport(
                ct, new String[] { "key", "count" }, new Object[] { "alpha", Integer.valueOf(3) });
        System.out.println("OPEN_TYPE:" + cds.get("key") + "=" + cds.get("count"));
    }
}
