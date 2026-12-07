import java.lang.instrument.Instrumentation;

public class ParamAgent {
    public static volatile Instrumentation inst;

    public static void premain(String args, Instrumentation instrumentation) {
        inst = instrumentation;
    }
}
