public class Test {
    public static void main(String[] args) {
        String[] arr = new String[3];
        if (arr[0] != null || arr[1] != null || arr[2] != null) throw new AssertionError("not null");
        arr[1] = "ok";
        if (!"ok".equals(arr[1])) throw new AssertionError("ref store");
        System.out.println("JVMS.2.11.5 passed");
    }
}
