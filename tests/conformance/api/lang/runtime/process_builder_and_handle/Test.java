import java.time.Duration;

public class Test {
    public static void main(String[] args) throws Exception {
        ProcessHandle self = ProcessHandle.current();
        System.out.println("PID_POS:" + (self.pid() > 0));
        System.out.println("ALIVE:" + self.isAlive());
        System.out.println("EQUALS_CURRENT:" + self.equals(ProcessHandle.current()));
        ProcessHandle.Info info = self.info();
        System.out.println("HAS_INFO:" + (info != null));
        System.out.println("HAS_START_TIME:" + info.startInstant().isPresent());
        System.out.println("HAS_COMMAND:" + info.command().isPresent());

        // Verify ProcessHandle.of(self.pid()) resolves self.
        ProcessHandle looked = ProcessHandle.of(self.pid()).orElse(null);
        System.out.println("OF_SELF:" + (looked != null && looked.pid() == self.pid()));

        // Verify ProcessBuilder environment mutation and redirectErrorStream flag.
        ProcessBuilder pb = new ProcessBuilder();
        pb.environment().put("RISTRETTO_CONFORMANCE_ENV_PROBE", "ok");
        pb.redirectErrorStream(true);
        System.out.println("ENV_SET:" + "ok".equals(pb.environment().get("RISTRETTO_CONFORMANCE_ENV_PROBE")));
        System.out.println("REDIRECT_ERR:" + pb.redirectErrorStream());
        if (Duration.ZERO.isNegative()) {
            throw new AssertionError("unreachable");
        }
    }
}
