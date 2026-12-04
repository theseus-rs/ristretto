module impl.mod {
    requires api.mod;
    provides api.Greeter with impl.HelloGreeter;
}
