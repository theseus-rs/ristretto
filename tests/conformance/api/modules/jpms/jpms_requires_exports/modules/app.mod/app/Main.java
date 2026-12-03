package app;

import core.api.CoreValue;
import lib.api.LibService;

public class Main {
    private static void check(boolean cond, String msg) {
        if (!cond) throw new AssertionError(msg);
    }

    public static void main(String[] args) {
        Module appMod = Main.class.getModule();
        Module libMod = LibService.class.getModule();
        Module coreMod = CoreValue.class.getModule();

        check(appMod.isNamed() && "app.mod".equals(appMod.getName()), "app.mod named");
        check(libMod.isNamed() && "lib.mod".equals(libMod.getName()), "lib.mod named");
        check(coreMod.isNamed() && "core.mod".equals(coreMod.getName()), "core.mod named");

        check(appMod.canRead(libMod), "app reads lib");
        check(appMod.canRead(coreMod), "app transitively reads core");
        check(libMod.isExported("lib.api", appMod), "lib.api exported to app");
        check(coreMod.isExported("core.api", appMod), "core.api exported to app");
        check("lib(core-v1)".equals(LibService.describe()), "transitive service value");
        check("core-v1".equals(CoreValue.tag()), "direct transitive call");

        System.out.println("API.MODULES.JPMS_REQUIRES_EXPORTS passed");
    }
}
