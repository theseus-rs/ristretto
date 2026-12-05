import com.sun.tools.attach.VirtualMachine;
import java.io.BufferedReader;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.Properties;

public class Test {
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
            // Invoke HotSpotVirtualMachine.executeJCmd via reflection to avoid needing --add-exports
            var method = vm.getClass().getMethod("executeJCmd", String.class);
            method.setAccessible(true);
            StringBuilder sb = new StringBuilder();
            try (InputStream in = (InputStream) method.invoke(vm, "VM.version");
                 BufferedReader reader = new BufferedReader(new InputStreamReader(in, StandardCharsets.UTF_8))) {
                String line;
                while ((line = reader.readLine()) != null) {
                    sb.append(line).append('\n');
                }
            }
            return javaVersion + "|" + sb.toString().trim();
        } finally {
            vm.detach();
        }
    }
}
