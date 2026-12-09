public class Test {
    static {
        System.loadLibrary("jni_mod");
    }

    private static native Module moduleOf(Class<?> cls);

    public static void main(String[] args) {
        Module strMod = moduleOf(String.class);
        Module testMod = moduleOf(Test.class);
        Module arrMod = moduleOf(int[].class);
        System.out.println("STR_MOD:" + strMod.getName() + ":" + (strMod == String.class.getModule()));
        System.out.println("TEST_NAMED:" + testMod.isNamed() + ":" + (testMod == Test.class.getModule()));
        System.out.println("ARR_MOD:" + arrMod.getName() + ":" + (arrMod == int[].class.getModule()));
    }
}
