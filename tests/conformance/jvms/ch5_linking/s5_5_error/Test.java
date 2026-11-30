public class Test {
    static class CustomErr extends Error {}
    static class Bad { static { if (true) throw new CustomErr(); } }
    public static void main(String[] args) {
        try {
            new Bad();
            throw new AssertionError("succeeded");
        } catch (CustomErr expected) {}
        System.out.println("JVMS.5.5.ERROR passed");
    }
}
