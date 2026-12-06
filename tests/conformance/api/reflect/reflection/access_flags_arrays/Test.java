import java.lang.reflect.AccessFlag;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Set;

public class Test {
    public interface PubIface {}
    protected interface ProtIface {}
    interface PkgIface {}
    private interface PrivIface {}
    protected static class ProtClass {}
    static class PkgClass {}

    private static void report(String label, Class<?> cls) {
        Set<AccessFlag> flags = cls.accessFlags();
        List<String> names = new ArrayList<>();
        for (AccessFlag f : flags) {
            names.add(f.name());
        }
        Collections.sort(names);
        System.out.println(label + ":" + names);
    }

    public static void main(String[] args) {
        report("int[]", int[].class);
        report("PubIface[]", PubIface[].class);
        report("ProtIface[]", ProtIface[].class);
        report("PkgIface[]", PkgIface[].class);
        report("PrivIface[]", PrivIface[].class);
        report("ProtClass[]", ProtClass[].class);
        report("PkgClass[]", PkgClass[].class);
    }
}
