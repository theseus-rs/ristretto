public class Test {
    public static void main(String[] args) {
        boolean[] flags = new boolean[4];
        for (boolean f : flags) if (f) throw new AssertionError("fresh boolean array not false");
        flags[1] = true;
        flags[3] = true;
        if (flags[0] || !flags[1] || flags[2] || !flags[3]) throw new AssertionError("boolean store/load");
        System.out.println("JVMS.2.3.4 passed");
    }
}
