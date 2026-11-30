public class Test {
    public static void main(String[] args) {
        Module base = Object.class.getModule();
        if (!"java.base".equals(base.getName()) || !base.isNamed() || !base.isExported("java.lang")) {
            throw new AssertionError("java.base module");
        }
        if (ModuleLayer.boot().findModule("java.base").orElse(null) != base) throw new AssertionError("boot layer");
        System.out.println("API.LANG.MODULE_LAYER passed");
    }
}
