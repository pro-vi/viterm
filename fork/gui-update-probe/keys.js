// Post test keys only to the pid of a disposable GUI inside checks-vm.
ObjC.import("CoreGraphics");
ObjC.import("Foundation");
function run(args) {
    const vm = ObjC.unwrap($.NSProcessInfo.processInfo.environment.objectForKey("CHECKS_VM"));
    if (vm !== "1") throw Error("checks VM only");
    const pid = Number(args[0]);
    if (!(pid > 1)) throw Error("missing probe pid");
    for (const instruction of args.slice(1)) {
        let [code, direction, flags] = instruction.split("/").map(Number);
        const event = $.CGEventCreateKeyboardEvent(null, code, direction === 1);
        $.CGEventSetFlags(event, flags || 0);
        $.CGEventPostToPid(pid,event);
        $.NSThread.sleepForTimeInterval(.045);
    }
}
