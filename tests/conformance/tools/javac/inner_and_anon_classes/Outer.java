public class Outer {
    private final String prefix;

    public Outer(String prefix) {
        this.prefix = prefix;
    }

    public class Inner {
        public String describe() {
            return Outer.this.prefix + ":inner";
        }
    }

    public Runnable makeTask(int count) {
        return new Runnable() {
            @Override
            public void run() {
                System.out.println(prefix + ":" + count);
            }
        };
    }
}
