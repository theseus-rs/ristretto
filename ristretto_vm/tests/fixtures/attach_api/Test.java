import com.sun.tools.attach.VirtualMachine;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.util.Properties;

public class Test {
    private static String readCommand(VirtualMachine vm, String command, Class<?>[] types, Object... args)
            throws Exception {
        var method = vm.getClass().getMethod(command, types);
        method.setAccessible(true);
        try (InputStream in = (InputStream) method.invoke(vm, args)) {
            return new String(in.readAllBytes(), StandardCharsets.UTF_8).trim();
        }
    }

    private static void checkDiagnosticFlags(VirtualMachine vm) throws Exception {
        Class<?>[] one = {String.class};
        Class<?>[] two = {String.class, String.class};
        String size = readCommand(vm, "printFlag", one, "MaxHeapSize");
        if (!size.matches("-XX:MaxHeapSize=[0-9]+")) throw new AssertionError(size);
        String name = "HeapDumpOnOutOfMemoryError";
        String before = readCommand(vm, "printFlag", one, name);
        boolean enabled = before.equals("-XX:+" + name);
        if (!enabled && !before.equals("-XX:-" + name)) throw new AssertionError(before);
        try {
            readCommand(vm, "setFlag", two, name, enabled ? "0" : "1");
            String after = readCommand(vm, "printFlag", one, name);
            if (!after.equals((enabled ? "-XX:-" : "-XX:+") + name)) throw new AssertionError(after);
        } finally {
            readCommand(vm, "setFlag", two, name, enabled ? "1" : "0");
        }
        if (!before.equals(readCommand(vm, "printFlag", one, name))) {
            throw new AssertionError("attach did not restore original flag");
        }
    }

    public static void main(String[] args) throws Exception {
        System.out.println(runSelfAttach());
    }

    public static String runSelfAttach() throws Exception {
        String pid = String.valueOf(ProcessHandle.current().pid());
        VirtualMachine vm = VirtualMachine.attach(pid);
        try {
            Properties sysProps = vm.getSystemProperties();
            String javaVersion = sysProps.getProperty("java.version");
            Properties agentProps = vm.getAgentProperties();
            if (javaVersion == null || javaVersion.isEmpty()) {
                throw new AssertionError("missing java.version from getSystemProperties()");
            }
            if (agentProps == null) {
                throw new AssertionError("getAgentProperties() returned null");
            }
            checkDiagnosticFlags(vm);
            String dump = readCommand(vm, "remoteDataDump", new Class<?>[]{Object[].class}, (Object) new Object[0]);
            if (!dump.contains("\"" + Thread.currentThread().getName() + "\"")
                    || !dump.contains("Test.runSelfAttach")) {
                throw new AssertionError("attach thread dump missed the requesting thread or frame: " + dump);
            }
            return javaVersion + "|" + readCommand(vm, "executeJCmd", new Class<?>[]{String.class}, "VM.version");
        } finally {
            vm.detach();
        }
    }
}
