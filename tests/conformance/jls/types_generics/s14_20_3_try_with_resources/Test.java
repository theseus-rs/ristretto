public class Test {
    static StringBuilder log = new StringBuilder();
    static class Res implements AutoCloseable {
        final String name;
        final boolean failClose;
        Res(String n, boolean f) { this.name = n; this.failClose = f; }
        public void close() {
            log.append(name);
            if (failClose) throw new IllegalStateException("close-" + name);
        }
    }
    public static void main(String[] args) {
        try (Res r1 = new Res("1", true); Res r2 = new Res("2", true)) {
            throw new RuntimeException("body");
        } catch (RuntimeException ex) {
            if (!"body".equals(ex.getMessage()) || !"21".equals(log.toString())) throw new AssertionError("order=" + log);
            Throwable[] sup = ex.getSuppressed();
            if (sup.length != 2 || !"close-2".equals(sup[0].getMessage()) || !"close-1".equals(sup[1].getMessage())) {
                throw new AssertionError("suppressed mismatch");
            }
        }
        System.out.println("JLS.14.20.3.TRY_WITH_RESOURCES passed");
    }
}
