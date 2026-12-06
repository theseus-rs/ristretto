//! Static help, connector listing, and interactive command reference text for `jdb`.

pub(super) const HELP_TEXT: &str = "\
Usage: jdb <options> <class> <arguments>

where options include:
    -? -h --help -help print this help message and exit
    -version          print version information and exit
    -sourcepath <directories separated by path separator>
                      directories in which to look for source files
    -attach <address>
                      attach to a running VM at the specified address using standard connector
    -listen <address>
                      wait for a running VM to connect at the specified address using standard connector
    -listenany
                      wait for a running VM to connect at any available address using standard connector
    -launch
                      launch VM immediately instead of waiting for 'run' command
    -listconnectors   list the connectors available in this VM
    -connect <connector-name>:<name1>=<value1>,...
                      connect to target VM using named connector with listed argument values
    -dbgtrace [flags] print info for debugging jdb
    -trackallthreads  Track all threads, including virtual threads.
    -tclient          run the application in the client compiler
    -tserver          run the application in the server compiler
    -R<option>        forward <option> to debuggee process if launched by jdb, otherwise ignored
    --java <path>     override the Java VM launcher executable path

options forwarded to debuggee process if launched by jdb (shorthand instead of using -R):
    -v -verbose[:class|gc|jni]
                      turn on verbose mode
    -D<name>=<value>  set a system property
    -classpath <directories>
    -cp <directories> list directories in which to look for classes
    -X<option>        non-standard target VM option

<class> is the name of the class to begin debugging
<arguments> are the arguments passed to the main() method of <class>

For command help type 'help' at jdb prompt
";

pub(super) const CONNECTORS_TEXT: &str =
    "\n  Connector: com.sun.jdi.SocketAttach  Transport: dt_socket
    description: Attaches by socket to other VMs

    Argument: timeout (no default)
    description: Timeout while waiting to attach

    Argument: hostname Default value: localhost
    description: Machine name to which to attach for VM connections

    Argument: port (no default)
    description: Port number to which to attach for VM connections

  Connector: com.sun.jdi.SocketListen  Transport: dt_socket
    description: Accepts socket connections initiated by other VMs

    Argument: timeout (no default)
    description: Timeout while waiting for connection

    Argument: port (no default)
    description: Port number at which to listen for VM connections

    Argument: localAddress (no default)
    description: Local address that the listener binds to

  Connector: com.sun.jdi.CommandLineLaunch  Transport: dt_socket
    description: Launches target using Java VM command line and attaches to it

    Argument: home (no default)
    description: Home directory of the SDK or runtime environment used to launch the application

    Argument: options (no default)
    description: Launched VM options

    Required Argument: main (no default)
    description: Main class and arguments, or if -jar is an option, the main jar file and arguments

    Argument: suspend Default value: true
    description: All threads will be suspended before execution of main

    Required Argument: vmexec Default value: java
    description: Name of the Java VM launcher

    Argument: includevirtualthreads Default value: n
    description: List of all threads includes virtual threads as well as platform threads.

  Connector: com.sun.jdi.RawCommandLineLaunch  Transport: dt_socket
    description: Launches target using user-specified command line and attaches to it

    Required Argument: command (no default)
    description: Raw command to start the debugged application VM

    Required Argument: address (no default)
    description: Address from which to listen for a connection after the raw command is run
";

pub(super) const INTERACTIVE_HELP_TEXT: &str = "\
** command list **
connectors                -- list available connectors and transports in this VM

run [class [args]]        -- start execution of application's main class

threads [threadgroup]     -- list threads in threadgroup. Use current threadgroup if none specified.
thread <thread id>        -- set default thread
suspend [thread id(s)]    -- suspend threads (default: all)
resume [thread id(s)]     -- resume threads (default: all)
where [<thread id> | all] -- dump a thread's stack
wherei [<thread id> | all]-- dump a thread's stack, with pc info
up [n frames]             -- move up a thread's stack
down [n frames]           -- move down a thread's stack
kill <thread id> <expr>   -- kill a thread with the given exception object
interrupt <thread id>     -- interrupt a thread

print <expr>              -- print value of expression
dump <expr>               -- print all object information
eval <expr>               -- evaluate expression (same as print)
set <lvalue> = <expr>     -- assign new value to field/variable/array element
locals                    -- print all local variables in current stack frame

classes                   -- list currently known classes
class <class id>          -- show details of named class
methods <class id>        -- list a class's methods
fields <class id>         -- list a class's fields

threadgroups              -- list threadgroups
threadgroup <name>        -- set current threadgroup to <name>
threadgroup               -- set current threadgroup back to the top level threadgroup

stop [go|thread] [<thread_id>] <at|in> <location>
                          -- set a breakpoint
clear <class id>.<method>[(argument_type,...)]
                          -- clear a breakpoint in a method
clear <class id>:<line>   -- clear a breakpoint at a line
clear                     -- list breakpoints
catch [uncaught|caught|all] <class id>|<class pattern>
                          -- break when specified exception occurs
ignore [uncaught|caught|all] <class id>|<class pattern>
                          -- cancel 'catch' for the specified exception
watch [access|all] <class id>.<field name>
                          -- watch access/modifications to a field
unwatch [access|all] <class id>.<field name>
                          -- discontinue watching access/modifications to a field
trace [go] methods [thread]
                          -- trace method entries and exits
trace [go] method exit | exits [thread]
                          -- trace method exits
untrace [methods]         -- stop tracing method entries and/or exits
step                      -- execute current line
step up                   -- execute until the current method returns to its caller
stepi                     -- execute current instruction
next                      -- step one line (step OVER calls)
cont                      -- continue execution from breakpoint

list [line number|method] -- print source code
use (or sourcepath) [source file path]
                          -- display or change the source path
exclude [<class pattern>, ... | \"none\"]
                          -- do not report step or method events for specified classes
classpath                 -- print classpath info from target VM

monitor <command>         -- execute command each time the program stops
monitor                   -- list monitors
unmonitor <monitor#>      -- delete a monitor
read <filename>           -- read and execute a command file

lock <expr>               -- print lock info for an object
threadlocks [thread id]   -- print lock info for a thread

pop                       -- pop the stack through and including the current frame
reenter                   -- same as pop, but current frame is reentered
redefine <class id> <class file name>
                          -- redefine the code for a class

disablegc <expr>          -- prevent garbage collection of an object
enablegc <expr>           -- permit garbage collection of an object

!!                        -- repeat last command
<n> <command>             -- repeat command n times
repeat                    -- show whether empty command repetition is enabled
repeat <on|off>           -- enable/disable empty command repetition
# <command>               -- discard (no-op)
help (or ?)               -- list commands
dbgtrace [flag]           -- same as dbgtrace command line option
version                   -- print version information
exit (or quit)            -- exit debugger
";
