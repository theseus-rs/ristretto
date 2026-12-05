import java.lang.instrument.Instrumentation;

public class AgentApp {
    private static String startup;

    public static void premain(String options, Instrumentation instrumentation) throws Exception {
        inspect("premain");
    }

    public static void agentmain(String options, Instrumentation instrumentation) throws Exception {
        inspect("agentmain");
    }

    private static void inspect(String entry) throws Exception {
        ClassLoader system = ClassLoader.getSystemClassLoader();
        Class<?> bootClass = Class.forName("BootCompanion", false, null);
        Class<?> appClass = Class.forName("AppCompanion", false, system);
        startup = entry + ":boot=" + (bootClass.getClassLoader() == null)
                + ":system=" + (appClass.getClassLoader() == system);
    }

    public static void main(String[] args) {
        System.out.println(startup);
    }
}

class BootCompanion {}
class AppCompanion {}
