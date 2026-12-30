#!/usr/bin/python3 -I
# covered.py <cover program> <busy programs>:<seconds>,... <name>=<folder with wezterm-gui, wezterm, wezterm-mux-server> ...
#
# Does the window of a mux client that nobody can see keep up with its panes on a busy machine? For each folder: a mux server of its own
# with 24 panes, each printing 20 coloured lines a second, and a GUI attached to it as an app of its own. After 15 s another window covers
# them; 45 s later the phases begin, each with its number of busy programs. The GUI's config runs a Lua loop of six million steps
# about every 0.1 s, for the work that status and tab title scripts give the main thread. An arm named `setting` gets NSAppSleepDisabled as a stored
# setting. Every 15 s it prints each GUI's priority, memory footprint, the processor time of its main
# thread and of its busiest other thread, its server's footprint, and how long its own socket took to answer a pane
# list. Run it in the checks VM:
#   checks-vm run --timeout 480 -- <this file> <cover> 4:60,6:60,8:60,12:60 base=<folder> changed=<folder>
import ctypes,os,re,subprocess as sp,sys,tempfile,threading,time
if os.environ.get('CHECKS_VM')!='1': sys.exit('run this in the checks VM')
cover,phases,arms=sys.argv[1],[tuple(map(int,p.split(':'))) for p in sys.argv[2].split(',')],[a.split('=',1) for a in sys.argv[3:]]; secs=45+sum(p[1] for p in phases)
T=tempfile.mkdtemp(prefix='cov.',dir='/private/tmp'); libc=ctypes.CDLL(None); cpus=os.cpu_count(); procs=[]; gui={}; mux={}
E={k:v for k,v in os.environ.items() if not k.startswith('WEZTERM')}
def plist(app,ident,exe):
    os.makedirs(app+'/Contents/MacOS'); open(app+'/Contents/Info.plist','w').write('<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>'+''.join(f'<key>{k}</key><string>{v}</string>' for k,v in (('CFBundleIdentifier',ident),('CFBundleExecutable',exe),('CFBundlePackageType','APPL')))+'<key>NSHighResolutionCapable</key><true/></dict></plist>')
def app(name,src,exe,args):
    a=f'{T}/{name}.app'; plist(a,'probe.covered.'+name,exe); sp.run(['cp',src,f'{a}/Contents/MacOS/{exe}'],check=True); sp.run(['codesign','--force','--sign','-',a],stderr=sp.DEVNULL)
    sp.run(['open','-n',a,'--args',*args],check=True,env=E); path=f'{a}/Contents/MacOS/{exe}'
    for _ in range(60):
        for l in sp.run(['ps','-axo','pid=,command='],capture_output=True,text=True).stdout.splitlines():
            p,c=l.split(None,1)
            if c.startswith(path): return int(p)
        time.sleep(.5)
    sys.exit(name+' did not open')
def usage(pid): # rusage_info_v2: after the 16 bytes of the uuid, user time, system time, ..., the eighth number is the footprint
    b=(ctypes.c_uint64*40)(); 
    if libc.proc_pid_rusage(pid,2,ctypes.byref(b)): return None
    return b[2+7]/1e6,(b[2]+b[3])*125/3/1e9
def threads(pid):
    c=[]
    for l in sp.run(['ps','-M','-p',str(pid)],capture_output=True,text=True).stdout.splitlines()[1:]:
        x=[f.split(':') for f in l.split() if re.fullmatch(r'\d+:\d\d\.\d\d',f)][:2]; c.append(sum(int(a)*60+float(b) for a,b in x))
    return (c[0],max(c[1:])) if len(c)>1 else (0,0)
open(T+'/print.py','w').write('''import os,time
i=0
while True:
    i+=1; os.write(1,("\\r\\n"+"".join("\\x1b[38;2;%d;%d;%dmword%d "%(i*7%256,k*37%256,(i+k)*11%256,i+k) for k in range(12))).encode()); time.sleep(.05)
''')
print('macOS',sp.run(['sw_vers','-productVersion'],capture_output=True,text=True).stdout.strip(),cpus,'cores')
try:
    for n,d in arms:
        open(f'{T}/server-{n}.lua','w').write(f"""local w=require 'wezterm'
w.on('mux-startup',function() local a={{'/usr/bin/python3','{T}/print.py'}}; local _,_,win=w.mux.spawn_window{{args=a}}; for i=2,24 do win:spawn_tab{{args=a}} end end)
return {{automatically_reload_config=false,unix_domains={{{{name='cov{n}',socket_path='{T}/{n}.sock'}}}},scrollback_lines=5000}}""")
        open(f'{T}/gui-{n}.lua','w').write(f"local w=require 'wezterm'; local function work() local x=0; for i=1,6000000 do x=x+i end; w.time.call_after(0.1,work) end; w.on('gui-attached',function() w.time.call_after(1,work) end)\nreturn {{front_end='WebGpu',automatically_reload_config=false,check_for_updates=false,scrollback_lines=5000,unix_domains={{{{name='cov{n}',socket_path='{T}/{n}.sock',no_serve_automatically=true}}}}}}")
        sp.run(['cp',d+'/wezterm-mux-server',f'{T}/mux-{n}'],check=True); sp.run(['cp',d+'/wezterm',f'{T}/cli-{n}'],check=True)
        procs.append(sp.Popen([f'{T}/mux-{n}','--config-file',f'{T}/server-{n}.lua'],env=dict(E,HOME=T),stdin=sp.DEVNULL,stdout=open(f'{T}/mux-{n}.log','w'),stderr=sp.STDOUT,cwd=T)); mux[n]=procs[-1].pid
    time.sleep(3)
    for n,d in arms:
        if n=='setting': sp.run(['defaults','write','probe.covered.setting','NSAppSleepDisabled','-bool','YES'],check=True)
        gui[n]=app(n,d+'/wezterm-gui','wezterm-gui',['--config-file',f'{T}/gui-{n}.lua','connect','cov'+n]); print(n,sp.run([f'{T}/cli-{n}','--version'],capture_output=True,text=True).stdout.strip(),'pid',gui[n])
    lists={n:None for n in gui}
    def ask(n):
        a=time.time()
        try: r=sp.run([f'{T}/cli-{n}','cli','--no-auto-start','list'],env=dict(E,WEZTERM_UNIX_SOCKET=os.path.expanduser(f'~/.local/share/wezterm/gui-sock-{gui[n]}')),capture_output=True,text=True,timeout=60); lists[n]=f'{time.time()-a:6.2f} s, {len(r.stdout.splitlines())-1:2d} panes' if r.returncode==0 else 'failed'
        except sp.TimeoutExpired: lists[n]='  none in 60 s'
    t0=time.time(); covered=False; stop=15+secs; plan=[]; at=60
    for n,d in phases: plan.append((at,n,d)); at+=d
    asks={}
    while time.time()-t0<stop:
        t=time.time()-t0
        if t>=15 and not covered: covered=True; app('cover',cover,'cover',[str(secs+20)]); print('covered')
        if plan and t>=plan[0][0]:
            _,k,d=plan.pop(0); procs+=[sp.Popen(['/usr/bin/python3','-c',f'import time\ne=time.time()+{d}\nwhile time.time()<e: pass']) for _ in range(k)]; print(k,'busy programs')
        out=f'{t:4.0f} s'
        for n,p in gui.items():
            u=usage(p); pri=sp.run(['ps','-o','pri=','-p',str(p)],capture_output=True,text=True).stdout.strip()
            out+=f'   {n}: priority {pri:>2}, {u[0]:5.0f} MB, main {threads(p)[0]:5.1f} s, other {threads(p)[1]:5.1f} s, server {(usage(mux[n]) or [0])[0]:4.0f} MB, list {lists[n]}' if u else f'   {n}: GONE'
            if n not in asks or not asks[n].is_alive(): asks[n]=threading.Thread(target=ask,args=(n,),daemon=True); asks[n].start()
        print(out,flush=True); time.sleep(max(0,15-(time.time()-t0-t)))
finally:
    for p in gui.values():
        try: os.kill(p,15)
        except ProcessLookupError: pass
    for p in procs: p.terminate()
    sp.run(['defaults','delete','probe.covered.setting','NSAppSleepDisabled'],stderr=sp.DEVNULL)
    for n,_ in arms: print('server',n,'errors:',[l[:160] for l in open(f'{T}/mux-{n}.log',errors='replace') if 'ERROR' in l][:3])
