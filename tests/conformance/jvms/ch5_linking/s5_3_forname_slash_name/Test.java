public class Test {
    public static void main(String[] args) {
        String[] invalid = {
            "java/lang/Object",
            "java/lang/String",
            "[Ljava/lang/Object;",
            "[[Ljava/lang/String;",
            "java.lang.Object/",
            "/java.lang.Object"
        };
        for (int i = 0; i < invalid.length; i++) {
            String name = invalid[i];
            try {
                Class.forName(name);
                System.out.println("ACCEPTED:" + name);
            } catch (ClassNotFoundException e) {
                System.out.println("REJECTED:" + name);
            }
        }
        try {
            Class<?> arr = Class.forName("[Ljava.lang.Object;");
            System.out.println("VALID_ARRAY:" + arr.getName());
        } catch (ClassNotFoundException e) {
            System.out.println("VALID_ARRAY_FAILED:" + e.getClass().getName());
        }
    }
}
