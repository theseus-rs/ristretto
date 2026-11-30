public class Test {
    static final ThreadLocal<Integer> tl = new ThreadLocal<Integer>() {
        @Override protected Integer initialValue() { return 1; }
    };
    static final InheritableThreadLocal<String> itl = new InheritableThreadLocal<String>();
    public static void main(String[] args) throws Exception {
        tl.set(42);
        itl.set("parent");
        final int[] childTl = new int[1];
        final String[] childItl = new String[1];
        Thread child = new Thread(new Runnable() {
            public void run() {
                childTl[0] = tl.get();
                tl.set(99);
                childItl[0] = itl.get();
            }
        });
        child.start(); child.join();
        if (tl.get() != 42 || childTl[0] != 1 || !"parent".equals(childItl[0])) throw new AssertionError("threadlocal");
        tl.remove();
        if (tl.get() != 1) throw new AssertionError("remove");
        System.out.println("API.LANG.THREAD_LOCAL passed");
    }
}
