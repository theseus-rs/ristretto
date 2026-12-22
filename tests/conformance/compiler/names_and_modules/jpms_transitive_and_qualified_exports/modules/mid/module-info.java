module mid {
    requires transitive api;
    exports mid;
    provides api.Greeter with mid.DefaultGreeter;
}
