public class Test {
    static final StringBuilder EVENTS = new StringBuilder();
    static int initializedValue;
    static { initializedValue = 42; EVENTS.append("clinit;"); }
    public static void main(String[] args) {
        EVENTS.append("main;");
        if (initializedValue != 42 || !"clinit;main;".equals(EVENTS.toString())) {
            throw new AssertionError("initial class not initialized before main: " + EVENTS);
        }
        System.out.println("JVMS.5.2 passed");
    }
}
