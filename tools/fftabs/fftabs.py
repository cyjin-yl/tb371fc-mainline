#!/usr/bin/python3
# SPDX-License-Identifier: AGPL-3.0-only
"""fftabs: drive Firefox through Marionette to restore the last session and
cycle tabs as fast as holding Ctrl+Tab, for the display-hang repro.

Start Firefox with --marionette first (listens on 127.0.0.1:2828).
Usage: fftabs.py restore            restore the previous session
       fftabs.py cycle [secs] [ms]  advance to the next tab every ms for secs
       fftabs.py count              print the number of tabs
"""
import json, socket, sys, time

class Marionette:
    def __init__(self, port=2828):
        for _ in range(60):
            try:
                self.s = socket.create_connection(("127.0.0.1", port), timeout=600)
                break
            except OSError:
                time.sleep(1)
        else:
            sys.exit("no marionette on port %d" % port)
        self.buf = b""
        self.id = 0
        self.recv()  # greeting
        self.cmd("WebDriver:NewSession", {"capabilities": {}})
        self.cmd("Marionette:SetContext", {"value": "chrome"})

    def recv(self):
        while b":" not in self.buf:
            self.buf += self.s.recv(65536)
        n, rest = self.buf.split(b":", 1)
        n = int(n)
        while len(rest) < n:
            rest += self.s.recv(65536)
        self.buf = rest[n:]
        return json.loads(rest[:n])

    def cmd(self, name, params):
        self.id += 1
        msg = json.dumps([0, self.id, name, params]).encode()
        self.s.sendall(str(len(msg)).encode() + b":" + msg)
        r = self.recv()
        if r[2]:
            sys.exit("%s: %s" % (name, r[2].get("message", r[2])))
        return r[3]

    def js(self, script, args=()):
        return self.cmd("WebDriver:ExecuteScript",
                        {"script": script, "args": list(args), "scriptTimeout": 3600000})["value"]

# Chrome-context script: runs in the browser window, where Ctrl+Tab's own
# handler is gBrowser.tabContainer.advanceSelectedTab(1, true).
CYCLE = """
const [secs, ms] = arguments;
const win = window;
const end = Date.now() + secs * 1000;
let n = 0;
return new Promise(done => {
  const t = win.setInterval(() => {
    if (Date.now() >= end) { win.clearInterval(t); done(n); return; }
    win.gBrowser.tabContainer.advanceSelectedTab(1, true);
    n++;
  }, ms);
});
"""

m = Marionette()
what = sys.argv[1] if len(sys.argv) > 1 else "count"
if what == "restore":
    print(m.js("""
      const ss = window.SessionStore;
      if (ss.canRestoreLastSession) { ss.restoreLastSession(); }
      return window.gBrowser.tabs.length;
    """), "tabs", flush=True)
elif what == "cycle":
    secs = float(sys.argv[2]) if len(sys.argv) > 2 else 120
    ms = int(sys.argv[3]) if len(sys.argv) > 3 else 25
    print("fftabs: %s switches" % m.js(CYCLE, (secs, ms)), flush=True)
else:
    print(m.js('return window.gBrowser.tabs.length;'), "tabs")
