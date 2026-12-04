package lib.api;

import core.api.CoreValue;

public class LibService {
    public static String describe() {
        return "lib(" + CoreValue.tag() + ")";
    }
}
