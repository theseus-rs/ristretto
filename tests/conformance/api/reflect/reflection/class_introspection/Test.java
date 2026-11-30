public class Test {
    public static void main(String[] args) throws Exception {
        Class<?> str = Class.forName("java.lang.String");
        Class<?> arr = Class.forName("[Ljava.lang.String;");
        if (!CharSequence.class.isAssignableFrom(str) || !str.isInstance("x") || !arr.isArray() || arr.getComponentType() != str) {
            throw new AssertionError("class introspection");
        }
        if (!int.class.isPrimitive() || int.class.getSuperclass() != null) throw new AssertionError("primitive");
        if (!"ok".equals(str.cast("ok")) || str.asSubclass(CharSequence.class) != str) throw new AssertionError("cast/asSubclass");
        System.out.println("API.REFLECT.CLASS_INTROSPECTION passed");
    }
}
