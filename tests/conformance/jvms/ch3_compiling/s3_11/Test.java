public class Test {
    int count = 10;
    public static void main(String[] args) {
        Test t = new Test();
        int old = t.count++;
        if (old != 10 || t.count != 11) throw new AssertionError("post-increment: old=" + old + " now=" + t.count);
        System.out.println("JVMS.3.11 passed");
    }
}
