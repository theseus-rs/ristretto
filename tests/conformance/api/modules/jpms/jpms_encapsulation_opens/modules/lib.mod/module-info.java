module lib.mod {
    exports lib.api;
    opens lib.opened;
    opens lib.qual to app.mod;
}
