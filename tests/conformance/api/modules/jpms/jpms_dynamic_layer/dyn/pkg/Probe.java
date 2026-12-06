package dyn.pkg;

public class Probe {
    public static String moduleName() {
        return Probe.class.getModule().getName();
    }
}
