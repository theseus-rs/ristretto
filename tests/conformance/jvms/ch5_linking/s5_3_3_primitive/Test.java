import java.lang.reflect.Modifier;
public class Test {
    public static void main(String[] args) throws Exception {
        Class<?>[] arrays = {
            boolean[].class, byte[].class, char[].class, short[].class,
            int[].class, long[].class, float[].class, double[].class,
            int[][].class, byte[][][].class
        };
        ClassLoader custom = new ClassLoader(Test.class.getClassLoader()) {};
        for (Class<?> arrayClass : arrays) {
            if (arrayClass.getClassLoader() != null) throw new AssertionError("loader not null");
            int mods = arrayClass.getModifiers();
            if (!Modifier.isPublic(mods) || !Modifier.isFinal(mods) || !Modifier.isAbstract(mods)) {
                throw new AssertionError("modifiers: " + mods);
            }
            Class<?> viaCustom = Class.forName(arrayClass.getName(), false, custom);
            if (viaCustom != arrayClass) throw new AssertionError("identity differed");
        }
        System.out.println("JVMS.5.3.3.PRIMITIVE passed");
    }
}
