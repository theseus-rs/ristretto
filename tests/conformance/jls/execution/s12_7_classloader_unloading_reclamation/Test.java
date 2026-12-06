import java.lang.ref.WeakReference;
import support.ClassBuilder;
import support.MemoryLoader;

public class Test {
    private static WeakReference<ClassLoader> createAndLoad() throws Exception {
        ClassBuilder cb = ClassBuilder.of("EphemeralType").withDefaultConstructor();
        MemoryLoader loader = new MemoryLoader(Test.class.getClassLoader(), true);
        loader.put("EphemeralType", cb.build());
        Class<?> loaded = Class.forName("EphemeralType", true, loader);
        if (!"EphemeralType".equals(loaded.getName())) {
            throw new AssertionError("unexpected class name");
        }
        return new WeakReference<ClassLoader>(loader);
    }

    public static void main(String[] args) throws Exception {
        WeakReference<ClassLoader> ref = createAndLoad();
        for (int i = 0; i < 40 && ref.get() != null; i++) {
            byte[][] churn = new byte[64][];
            for (int j = 0; j < churn.length; j++) {
                churn[j] = new byte[16384];
            }
            System.gc();
            Thread.sleep(25);
        }
        System.out.println("UNLOADED:" + (ref.get() == null));
    }
}
