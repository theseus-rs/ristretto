import java.lang.reflect.Modifier;

public class Test {
    static final StringBuilder EVENTS = new StringBuilder();
    static int initializedValue;

    static {
        initializedValue = 42;
        EVENTS.append("clinit;");
    }

    public static void main(String[] args) throws Exception {
        EVENTS.append("main;");
        if (initializedValue != 42 || !"clinit;main;".equals(EVENTS.toString())) {
            throw new AssertionError("initial class was not initialized before main: " + EVENTS);
        }
        primitiveArrays();
        System.out.println("Startup and primitive arrays passed");
    }

    static void primitiveArrays() throws Exception {
        Class<?>[] arrays = {
            boolean[].class, byte[].class, char[].class, short[].class,
            int[].class, long[].class, float[].class, double[].class,
            int[][].class, byte[][][].class
        };
        ClassLoader custom = new ClassLoader(Test.class.getClassLoader()) {};
        for (Class<?> arrayClass : arrays) {
            if (arrayClass.getClassLoader() != null) {
                throw new AssertionError("primitive array loader not null: " + arrayClass.getName());
            }
            int mods = arrayClass.getModifiers();
            if (!Modifier.isPublic(mods) || !Modifier.isFinal(mods) || !Modifier.isAbstract(mods)) {
                throw new AssertionError("unexpected modifiers for " + arrayClass.getName() + ": " + mods);
            }
            Class<?> viaCustom = Class.forName(arrayClass.getName(), false, custom);
            if (viaCustom != arrayClass || viaCustom.getClassLoader() != null) {
                throw new AssertionError("primitive array identity differed via custom loader: " + arrayClass.getName());
            }
        }
    }
}
