"""Runs the built Linux programs against each other as people would use them.

Two containers are two PCs in the same network (scripts/linux-pc: systemd, a
desktop, the user "oma"). This script looks at their screens, reads what is
there (OCR) and clicks with the mouse: a one-time session in the local network
with no relay and no setup, permanent access, turning it off, updating and
uninstalling. scripts/smoke.sh starts it.
"""

import json
import os
import queue
import re
import subprocess
import sys
import threading
import time

import cv2
import numpy as np
from rapidocr_onnxruntime import RapidOCR

IMAGE = os.environ.get('SMOKE_IMAGE', 'newhelp-linux-pc')
ENV = ['DISPLAY=:0', 'XAUTHORITY=/run/user/1001/xauth', 'XDG_RUNTIME_DIR=/run/user/1001', 'LANG=en_US.UTF-8',
       'DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1001/bus', 'XDG_SESSION_TYPE=x11', 'HOME=/home/oma']


def step(text):
    print(f'\033[36m==> {text}\033[0m', flush=True)


def check(ok, text):
    if not ok:
        raise SystemExit(f'\033[31mFAILED: {text}\033[0m')
    print(f'    ok: {text}', flush=True)


def wait(what, f, seconds=30):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if value := f():
            return value
        time.sleep(0.5)
    raise SystemExit(f'\033[31mFAILED: {what} after {seconds} s\033[0m')


class PC:
    """A Linux PC with someone in front of it."""

    all = []
    ocr = None
    shots = 'smoke'

    def __init__(self, name, files):
        self.name = name
        args = ['--privileged', '--cgroupns=host', '-v', '/sys/fs/cgroup:/sys/fs/cgroup:rw', '--tmpfs', '/run', '--tmpfs',
                '/tmp', '--hostname', name, '--name', f'newhelp-smoke-{name}', '--label', 'newhelp-smoke']
        self.id = docker('run', '-d', *args, IMAGE).strip()
        PC.all.append(self)
        for source, target in files.items():
            docker('cp', source, f'{self.id}:{target}')
            self.root(f'chown oma:oma {target}; chmod 755 {target}')
        self.count = 0
        wait(f'the desktop of {name}', lambda: self.root('pgrep openbox', check=False), 60)

    def root(self, command, check=True):
        return docker('exec', self.id, 'bash', '-c', command, check=check)

    def oma(self, command, check=True):
        return docker('exec', *self.as_oma(), self.id, 'bash', '-c', command, check=check)

    def as_oma(self):
        return ['-u', 'oma', '-w', '/home/oma', *(x for e in ENV for x in ('-e', e))]

    def start(self, command):
        """Starts a program on the desktop, as its menu does."""
        # Not a child of docker exec, which ends it.
        docker('exec', '-d', *self.as_oma(), self.id, 'bash', '-c', f'{command} >>/home/oma/out.log 2>&1')

    def screen(self, name=None):
        png = subprocess.run(['docker', 'exec', *self.as_oma(), self.id, 'import', '-window', 'root', 'png:-'],
                             capture_output=True, timeout=30).stdout
        if name:
            self.count += 1
            with open(f'{PC.shots}/{self.name}-{self.count:02}-{re.sub("[^A-Za-z0-9]+", "", name)}.png', 'wb') as f:
                f.write(png)
        return cv2.imdecode(np.frombuffer(png, np.uint8), cv2.IMREAD_COLOR)

    def read(self, picture=None):
        """What is on the screen: (text, x, y) of each line, y from the top."""
        picture = self.screen() if picture is None else picture
        PC.ocr = PC.ocr or RapidOCR()
        # The desktop is black: only what is on it needs reading.
        lit = picture.max(axis=2) > 40
        (rows, columns) = (np.flatnonzero(lit.any(axis=n)) for n in (1, 0))
        if not rows.size:
            return []
        (top, left) = (rows[0], columns[0])
        part = cv2.resize(picture[top:rows[-1] + 1, left:columns[-1] + 1], None, fx=2, fy=2, interpolation=cv2.INTER_CUBIC)
        found, _ = PC.ocr(part)
        return [(text, left + sum(p[0] for p in box) / 8, top + sum(p[1] for p in box) / 8) for box, text, _ in found or []]

    def find(self, pattern, seconds=60):
        """Waits for a line that matches; the letters OCR mixes up are in the
        patterns' hands."""
        end = time.monotonic() + seconds
        while True:
            lines = self.read()
            for line in lines:
                if re.search(pattern, line[0]):
                    return line
            if time.monotonic() > end:
                self.screen('failed')
                raise SystemExit(f'\033[31mFAILED: no {pattern!r} on the screen of {self.name} after {seconds} s. '
                                 f'There is: {[line[0] for line in lines]}\033[0m')

    def click(self, pattern, seconds=60, settle=0.0):
        self.find(pattern, seconds)
        time.sleep(settle)
        text, x, y = self.find(pattern, 20)
        self.screen(pattern)
        self.oma(f'xdotool mousemove {int(x)} {int(y)} sleep 0.1 click 1')
        time.sleep(0.4)
        print(f'    {self.name} clicked: {text}', flush=True)


def docker(*args, check=True):
    done = subprocess.run(['docker', *args], capture_output=True, text=True, timeout=300)
    if check and done.returncode:
        raise SystemExit(f'\033[31mFAILED: docker {" ".join(args)}: {done.stdout}{done.stderr}\033[0m')
    return done.stdout


class Mcp:
    """The supporter's MCP server, as an AI agent uses it."""

    def __init__(self, command):
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.id = 0
        self.lines = queue.Queue()
        threading.Thread(target=self.pump, daemon=True).start()
        self.send('initialize', {'protocolVersion': '2025-06-18', 'capabilities': {},
                                 'clientInfo': {'name': 'smoke', 'version': '1'}})
        self.receive()
        self.write({'jsonrpc': '2.0', 'method': 'notifications/initialized'})

    def pump(self):
        for line in self.process.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def write(self, message):
        self.process.stdin.write(json.dumps(message) + '\n')
        self.process.stdin.flush()

    def send(self, method, params):
        self.id += 1
        self.write({'jsonrpc': '2.0', 'id': self.id, 'method': method, 'params': params})

    def receive(self, seconds=90):
        end = time.monotonic() + seconds
        while True:
            try:
                line = self.lines.get(timeout=max(0.1, end - time.monotonic()))
            except queue.Empty:
                raise SystemExit(f'\033[31mFAILED: no answer from the supporter in {seconds} s\033[0m')
            if line is None:
                raise SystemExit('\033[31mFAILED: the supporter ended\033[0m')
            if (message := json.loads(line)).get('id') == self.id:
                return message

    def call(self, tool, **arguments):
        self.send('tools/call', {'name': tool, 'arguments': arguments})

    def answer(self, seconds=90):
        m = self.receive(seconds)
        if 'error' in m:
            return f'ERROR: {m["error"]["message"]}'
        text = '\n'.join(c.get('text') or f'<{c["type"]} {c.get("mimeType")} {len(c.get("data", ""))}>'
                         for c in m['result']['content'])
        text = f'ERROR: {text}' if m['result'].get('isError') else text
        print(f'    answer: {" ".join(text.split())[:300]}', flush=True)
        return text

    def tool(self, tool, **arguments):
        self.call(tool, **arguments)
        return self.answer()


def number(line):
    return re.sub(r'\D', '', line[0])


def main():
    bin_dir = os.path.abspath(sys.argv[1])
    PC.shots = os.environ.get('SMOKE_SHOTS', os.path.join(bin_dir, 'smoke'))
    os.makedirs(PC.shots, exist_ok=True)
    helper, supporter = f'{bin_dir}/NewHelp-linux-amd64', f'{bin_dir}/supporter-linux-amd64'
    oma = PC('oma-pc', {helper: '/home/oma/NewHelp'})
    tom = PC('tom-pc', {supporter: '/home/oma/supporter'})
    # As on many PCs: the firewall of the PC that gets help is on.
    oma.root('systemctl enable --now firewalld')

    step('One-time help in the local network, with no relay and no setup')
    oma.start('./NewHelp --lang en')
    oma.click('^Get help now')
    code = number(oma.find(r'^\d{4}\s*\d{4}$'))
    ports = 'firewall-cmd --list-ports; firewall-cmd --list-rich-rules'
    check('478' in oma.root(ports), 'the firewall lets supporters in')
    mcp = Mcp(['docker', 'exec', '-i', *tom.as_oma(), tom.id, './supporter', 'mcp'])
    check(code[:4] in mcp.tool('list_nearby'), 'the PC is found')
    mcp.call('connect', code=code)
    tom.click('^Yes$')  # Supervised
    oma.click('^Allow$', settle=2)
    text = mcp.answer()
    check(session := re.search(r'Connected as (s\d+)', text), 'connected')
    session = session[1]

    step('Tools')
    text = mcp.tool('run_shell', session=session, script='uname -s; id -u', note='Look at the system')
    check(re.search(r'Linux\s+0\b', text), 'a read-only script runs as root without asking')
    file = '/home/oma/newhelp-smoke.txt'
    text = mcp.tool('run_powershell', session=session, script='Get-Service', note='The wrong language')
    check(text.startswith('ERROR') and 'run_shell' in text, 'PowerShell is refused')
    mcp.call('run_shell', session=session, script=f"printf 'Grün %s' $((40 + 2)) > {file}; cat {file}", note='Write a test file')
    tom.click('^Approve$', settle=1)
    check('Grün 42' in mcp.answer(), 'an approved change runs')
    mcp.call('write_file', session=session, path=file, content='written', note='Write a test file')
    tom.click('^Decline$', settle=1)
    check(re.search('^ERROR: .*declined', mcp.answer()), 'a declined change does not run')
    check('Grün 42' in mcp.tool('read_file', session=session, path=file), 'the file is as before')
    check('Ubuntu' in mcp.tool('system_info', session=session), 'system information')
    text = mcp.tool('screenshot', session=session)
    check(text.startswith('ERROR: Screen view is off'), 'no screenshot without consent')
    mcp.call('request_screen_view', session=session, note='See the error message')
    oma.click('^Allow$', settle=2)
    mcp.answer()
    check('<image image/jpeg' in mcp.tool('screenshot', session=session), 'a screenshot with consent')

    step('Permanent access, without a relay')
    mcp.call('request_permanent_access', session=session, pc_name='Smoke PC', note='Help while you are away')
    tom.click('^Yes$')
    oma.click('^Allow$', settle=6)
    text = mcp.answer(180)
    check(not text.startswith('ERROR'), 'permanent access is set up')
    check('active' == oma.root('systemctl is-active newhelp').strip(), 'the service runs')
    check('enabled' == oma.root('systemctl is-enabled newhelp').strip(), 'the service starts with the PC')
    mcp.tool('end_session', session=session)
    oma.click('^Close$')
    wait('the one-time helper ended', lambda: not oma.root('pgrep NewHelp', check=False))

    step('Connecting with nobody at the PC')
    connect(mcp, tom)
    session = 's2'
    mcp.call('run_shell', session=session, script='touch /root/newhelp-smoke; id -un', note='Who runs this')
    tom.click('^Approve$', settle=1)
    check('root' in mcp.answer(), 'scripts run in the service, as root')
    text = mcp.tool('screenshot', session=session)
    check(text.startswith('ERROR: Screen view is off'), 'no screenshot without consent')
    mcp.call('request_screen_view', session=session, note='See the error message')
    oma.click('^Allow$', settle=2)
    mcp.answer()
    text = mcp.tool('screenshot', session=session)
    check('<image image/jpeg' in text, "a screenshot by the part in the user's session")
    oma.find('is connected')
    check(True, 'the banner is on the screen')
    oma.screen('banner')
    mcp.tool('end_session', session=session)

    step('Restarting the PC')
    docker('restart', oma.id)
    wait('the desktop is back', lambda: oma.root('pgrep openbox', check=False), 60)
    wait('the part in the session is back', lambda: oma.root('pgrep -u oma helper', check=False), 60)
    connect(mcp, tom)
    mcp.tool('end_session', session='s3')

    step('Turning permanent access off, as a user would')
    oma.root('desktop-file-validate /usr/local/share/applications/newhelp*.desktop')
    line = oma.root("sed -n 's/^Exec=//p' /usr/local/share/applications/newhelp-turn-off.desktop").strip()
    oma.start(f'{line} --lang en')
    oma.click('^Yes$')
    oma.find('Permanent access is off')
    oma.click('^OK$')
    wait('the service is gone', lambda: 'newhelp' not in oma.root('systemctl list-unit-files newhelp.service', check=False))
    check(oma.root('ls /opt/newhelp/bin/helper'), 'the program stays')

    step('Uninstalling')
    oma.start('/opt/newhelp/bin/helper uninstall --lang en')
    oma.click(r'^\W*Remove$')
    oma.find('was removed')
    oma.click('^Close$')
    left = 'ls -d /opt/newhelp /etc/systemd/system/newhelp* /usr/local/share/applications/newhelp* 2>/dev/null'
    check(not oma.root(left, check=False).strip(), 'the program and its entries are gone')
    check('478' not in oma.root(ports), 'the firewall is as before')
    log = oma.root('cat /var/lib/newhelp/activity.log')
    check('Permanent access turned off' in log, 'the activity log stays')
    print(''.join(f'    log: {line}\n' for line in log.splitlines()), end='')
    print('\033[32mAll good.\033[0m')


def connect(mcp, tom):
    # The service may still be starting.
    for _ in range(10):
        mcp.call('connect', code='Smoke PC')
        try:
            tom.click('^Yes$', 20)
        except SystemExit:
            print(mcp.answer())
            continue
        if 'Connected as' in mcp.answer():
            return check(True, 'connected by name')
        time.sleep(3)
    check(False, 'connected by name')


def run(scenario):
    try:
        scenario()
    except BaseException:
        for pc in PC.all:
            try:
                pc.screen('end')
            except Exception as e:
                print(e)
            print(f'--- {pc.name}')
            print(pc.root('tail -n 30 /home/oma/out.log /var/lib/newhelp/activity.log /home/oma/.config/newhelp/audit.log; '
                          'journalctl --no-pager -n 40 -u newhelp; ps -eo user,pid,args | grep -i [n]ewhelp',
                          check=False))
        raise
    finally:
        if not os.environ.get('SMOKE_KEEP'):
            for pc in PC.all:
                docker('rm', '-f', pc.id, check=False)


if __name__ == '__main__':
    run(main)
