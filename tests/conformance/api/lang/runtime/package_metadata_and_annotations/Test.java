import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;

public class Test {
    @Retention(RetentionPolicy.RUNTIME)
    public @interface PkgTag {
        String value();
    }

    static final class PkgLoader extends ClassLoader {
        PkgLoader(ClassLoader parent) {
            super(parent);
        }

        Package defineSample(String name, String specVer, String implVer) {
            return definePackage(name, "SpecTitle", specVer, "SpecVendor", "ImplTitle", implVer, "ImplVendor", null);
        }

        Package[] listPackages() {
            return getPackages();
        }
    }

    public static void main(String[] args) {
        PkgLoader loader = new PkgLoader(Test.class.getClassLoader());
        Package p = loader.defineSample("conformance.pkg.sample", "2.4.1", "2.4.1-r1");
        System.out.println("NAME:" + p.getName());
        System.out.println("SPEC_TITLE:" + p.getSpecificationTitle());
        System.out.println("COMPAT_2_0:" + p.isCompatibleWith("2.0"));
        System.out.println("COMPAT_2_4_1:" + p.isCompatibleWith("2.4.1"));
        System.out.println("COMPAT_2_5:" + p.isCompatibleWith("2.5"));
        System.out.println("COMPAT_3_0:" + p.isCompatibleWith("3.0"));
        try {
            p.isCompatibleWith("not-a-number");
            System.out.println("BAD_VER:UNEXPECTED_OK");
        } catch (NumberFormatException e) {
            System.out.println("BAD_VER:NumberFormatException");
        }

        Package[] all = loader.listPackages();
        boolean anyNull = false;
        boolean foundDefined = false;
        for (int i = 0; i < all.length; i++) {
            if (all[i] == null) {
                anyNull = true;
            } else if ("conformance.pkg.sample".equals(all[i].getName())) {
                foundDefined = true;
            }
        }
        System.out.println("ANY_NULL:" + anyNull + " FOUND_DEFINED:" + foundDefined);

        Package langPkg = String.class.getPackage();
        System.out.println("JAVA_LANG:" + (langPkg != null ? langPkg.getName() : "null"));
    }
}
