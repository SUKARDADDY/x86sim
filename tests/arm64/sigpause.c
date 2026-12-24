// tests/arm64/sigpause.c: a signal that arrives just before pause(). A fork child installs a handler, says so and calls pause(); its
// parent signals it at once, and the handler ends it with exit(7). The translator recorded a signal that came between
// translated code and the wait, and the child slept on: one round in five.
// Usage: sigpause.sim [rounds] (default 200). Prints one line; exit status 1 if a child was still there after 5 s.
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

static void on_usr1(int sig) { (void)sig; _exit(7); }

int main(int argc, char **argv) {
    const int rounds = argc > 1 ? atoi(argv[1]) : 200;
    int hung = 0, bad = 0, n = 0;
    for (; n < rounds && !hung; n++) {
        int go[2];
        pipe(go);
        const pid_t pid = fork();
        if (pid == 0) {
            signal(SIGUSR1, on_usr1);
            write(go[1], "x", 1);
            for (;;)
                pause();
        }
        char c;
        read(go[0], &c, 1);
        close(go[0]);
        close(go[1]);
        kill(pid, SIGUSR1);
        int status = 0, i = 0;
        while (i < 5000 && waitpid(pid, &status, WNOHANG) != pid)
            i++, usleep(1000);
        if (i == 5000) {
            hung++;
            kill(pid, SIGKILL);
            waitpid(pid, &status, 0);
        } else if (!WIFEXITED(status) || WEXITSTATUS(status) != 7)
            bad++;
    }
    printf("sigpause: %d rounds, %d hung, %d with another status\n", n, hung, bad);
    return hung || bad;
}
