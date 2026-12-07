public class Test {
    static final class InspectLoader extends ClassLoader {
        InspectLoader(ClassLoader parent) {
            super(parent);
        }

        Package[] inspectPackages() {
            return getPackages();
        }
    }

    public static void main(String[] args) {
        Package[] all = Package.getPackages();
        int nullCountAll = 0;
        boolean sawJavaLang = false;
        for (Package p : all) {
            if (p == null) {
                nullCountAll++;
            } else if ("java.lang".equals(p.getName())) {
                sawJavaLang = true;
            }
        }
        InspectLoader loader = new InspectLoader(Test.class.getClassLoader());
        Package[] custom = loader.inspectPackages();
        int nullCountCustom = 0;
        for (Package p : custom) {
            if (p == null) {
                nullCountCustom++;
            }
        }
        System.out.println("NULL_ALL:" + nullCountAll + "|NULL_CUSTOM:" + nullCountCustom + "|HAS_LANG:" + sawJavaLang);
    }
}
