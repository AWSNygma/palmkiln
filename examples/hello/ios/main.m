// Xcode host: all app logic lives in Rust (libhello.a).
extern void hello_main(void);

int main(int argc, char *argv[]) {
    (void)argc; (void)argv;
    hello_main();
    return 0;
}
