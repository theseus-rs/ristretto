public class Test {
    public static void main(String[] args) throws Exception {
        Object o = new Object();
        try { o.wait(1L); throw new AssertionError("wait"); } catch (IllegalMonitorStateException expected) {}
        try { o.notify(); throw new AssertionError("notify"); } catch (IllegalMonitorStateException expected) {}
        try { o.notifyAll(); throw new AssertionError("notifyAll"); } catch (IllegalMonitorStateException expected) {}
        System.out.println("JLS.17.2.ILLEGAL_MONITOR_STATE passed");
    }
}
