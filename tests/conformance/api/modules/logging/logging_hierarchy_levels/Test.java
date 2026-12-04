import java.util.*;
import java.util.logging.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        Logger parent = Logger.getLogger("com.ristretto.test");
        Logger child = Logger.getLogger("com.ristretto.test.sub");
        parent.setUseParentHandlers(false);
        parent.setLevel(Level.INFO);
        child.setLevel(null); // inherit from parent

        List<String> captured = new ArrayList<>();
        SimpleFormatter fmt = new SimpleFormatter();
        Handler handler = new Handler() {
            @Override
            public void publish(LogRecord record) {
                if (isLoggable(record)) {
                    captured.add(record.getLevel().getName() + ":" + record.getMessage() + ":" + fmt.format(record).contains(record.getMessage()));
                }
            }
            @Override public void flush() {}
            @Override public void close() {}
        };
        handler.setFilter(r -> !r.getMessage().contains("DROP"));
        parent.addHandler(handler);

        Checks.assertTrue(child.getParent() == parent, "child parent link");
        child.fine("debug-ignored");
        child.info("hello-info");
        child.warning("DROP-this");
        child.severe("critical-msg");

        Checks.assertEquals(captured.size(), 2, "two records passed level and filter");
        Checks.assertEquals(captured.get(0), "INFO:hello-info:true", "first record");
        Checks.assertEquals(captured.get(1), "SEVERE:critical-msg:true", "second record");

        parent.removeHandler(handler);
        System.out.println("API.MODULES.LOGGING_HIERARCHY_LEVELS passed");
    }
}
