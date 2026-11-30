public class Test {
    private int secret = 7;
    int compute(final int k) {
        class Local { int val() { return secret + k; } }
        Runnable r = new Runnable() { public void run() { secret += 3; } };
        r.run();
        return new Local().val();
    }
    public static void main(String[] args) {
        if (new Test().compute(5) != 15) throw new AssertionError("inner capture");
        System.out.println("JLS.15.9.ANONYMOUS_INNER_CAPTURE passed");
    }
}
