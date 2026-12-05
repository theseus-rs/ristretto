import jdk.jfr.internal.JVM;
import jdk.jfr.internal.LogTag;
public class JfrLogLevels {
    public static void main(String[] args) {
        for (int level = 1; level <= 5; level++) {
            JVM.log(LogTag.JFR.ordinal(), level, "fixture level " + level);
            JVM.logEvent(level, new String[]{"event " + level + " first", "event " + level + " last"}, level % 2 == 0);
        }
        JVM.uncaughtException(new Thread("recorder-probe"), new IllegalStateException("fixture"));
    }
}
