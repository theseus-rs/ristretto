import java.util.Arrays;
import java.util.List;
import java.util.Properties;
import jdk.internal.misc.VM;
import jdk.internal.vm.VMSupport;

public class Test {
    public static void main(String[] args) {
        String[] runtimeArgs = VM.getRuntimeArguments();
        List<String> argList = Arrays.asList(runtimeArgs);
        System.out.println("runtimeArgs.nonNull=" + (runtimeArgs != null));
        System.out.println("runtimeArgs.hasEa=" + argList.contains("-ea"));

        long uid = VM.getuid();
        long euid = VM.geteuid();
        long gid = VM.getgid();
        long egid = VM.getegid();
        System.out.println("uid.valid=" + (uid >= -1));
        System.out.println("euid.valid=" + (euid >= -1));
        System.out.println("gid.valid=" + (gid >= -1));
        System.out.println("egid.valid=" + (egid >= -1));
        System.out.println("uid.eq.euid=" + (uid == euid));
        System.out.println("gid.eq.egid=" + (gid == egid));

        String tmpDir = VMSupport.getVMTemporaryDirectory();
        System.out.println("tmpDir.nonEmpty=" + (tmpDir != null && !tmpDir.isEmpty()));

        Properties agentProps = VMSupport.getAgentProperties();
        System.out.println("agentProps.nonNull=" + (agentProps != null));
    }
}
