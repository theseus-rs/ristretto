public class Test {
    public static void main(String[] args) throws Exception {
        Class<?> str = Class.forName("java.lang.String");
        Class<?> obj = Class.forName("java.lang.Object");
        Class<?> list = Class.forName("java.util.ArrayList");
        if (str != String.class || obj != Object.class || list == null) {
            throw new AssertionError("platform class resolution");
        }
        System.out.println("JVMS.2.12 passed");
    }
}
