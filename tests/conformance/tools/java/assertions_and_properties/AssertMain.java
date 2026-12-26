public class AssertMain {
    public static void main(String[] args) {
        boolean ea = false;
        assert (ea = true);
        System.out.println("ea=" + ea + ",flag=" + System.getProperty("demo.flag"));
    }
}
