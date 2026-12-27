# Herramientas de prueba de la versión 21

Son nuestras; no llevan nada del juego. Van aquí como texto porque git ignora los `.lua` a propósito. Para sacarlas a una
carpeta (`@T@` y `@PZ@` se cambian solos por esa carpeta y por la del repositorio):

```bash
python3 - docs/HERRAMIENTAS-V21.md "$HOME/herr" "$PWD" <<'FIN'
import re, sys, os
texto, t, pz = open(sys.argv[1]).read(), os.path.abspath(sys.argv[2]), os.path.abspath(sys.argv[3])
for nombre, cuerpo in re.findall(r'^## `([^`]+)`\n.*?^~~~\w*\n(.*?)^~~~$', texto, re.S | re.M):
    ruta = os.path.join(t, nombre); os.makedirs(os.path.dirname(ruta), exist_ok=True)
    open(ruta, 'w').write(cuerpo.replace('@T@', t).replace('@PZ@', pz))
    print(ruta)
FIN
```

Después, una vez:

```bash
T="$HOME/herr"; mkdir -p "$T/ca/mods" && : > "$T/inada.txt" && gcc -shared -fPIC -O1 -o "$T/bar/prof21m.so" "$T/bar/prof21m.c" -lrt -ldl && cd "$T/bar" && cat base.lua ventanas_.lua > ventanas.lua && cat base.lua suelo_.lua > suelo.lua
```

Cómo se usan está en [CONTINUAR-V21.md](CONTINUAR-V21.md), apartado 4.

## `inc.sh`

Cargo con salida a un registro que termina en `exit N`.

~~~bash
# inc.sh <log> <cargo args...>: like cargo2.sh, keeping what did not change
S=@T@; L=$S/$1; shift; : > $L
cd @PZ@; export CARGO_INCREMENTAL=1 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
cargo "$@" >> $L 2>&1; echo "exit $?" >> $L
~~~

## `win.sh`

Comprueba que compila para Windows.

~~~bash
cd @PZ@
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
S=@T@
cargo check --offline --locked --target x86_64-pc-windows-gnu -p pz-client > $S/win.log 2>&1
echo "exit $?" >> $S/win.log
~~~

## `correr.py`

Pasa todos los programas de prueba ya compilados (`inc.sh tt.log test --workspace --no-run --offline` antes) y dice cuáles fallan.

~~~python
import re,subprocess,sys,os,shutil
from concurrent.futures import ThreadPoolExecutor
S='@T@/'; R='@PZ@/'
jobs=[]; 
for l in open(S+sys.argv[1]):
    m=re.search(r'Executable (?:unittests )?(\S+) \((target/\S+)\)',l)
    if m:
        name=os.path.basename(m[2]); crate=None
        jobs.append((m[1],R+m[2],name))
import glob,json
meta=json.loads(subprocess.run(['cargo','metadata','--offline','--no-deps','--format-version','1'],cwd=R,capture_output=True,text=True).stdout)
dirs={}
for p in meta['packages']:
    for t in p['targets']: dirs.setdefault((t['name'].replace('-','_'),os.path.relpath(t['src_path'],os.path.dirname(p['manifest_path']))),os.path.dirname(p['manifest_path']))
todo=[]
for src,path,name in jobs:
    base=re.sub(r'-[0-9a-f]{16}$','',name)
    d=dirs.get((base,src)) or R
    c=S+'tb/'+name; 
    if not os.path.exists(c):
        try: os.link(path,c)
        except OSError: shutil.copy(path,c)
    todo.append((c,d,base,src))
def run(j):
    c,d,b,s=j
    try: r=subprocess.run([c,'--test-threads=2'],cwd=d,capture_output=True,text=True,errors='replace',timeout=600,env={**os.environ,'CARGO_MANIFEST_DIR':d})
    except subprocess.TimeoutExpired: return (b+' '+s,0,1,'TIMEOUT')
    m=re.findall(r'(\d+) passed; (\d+) failed',r.stdout)
    p=sum(int(a) for a,_ in m); f=sum(int(a) for _,a in m)
    if r.returncode and not f: f=1
    return (b+' '+s,p,f,'' if not f else '\n'.join(re.findall(r'^test .*FAILED$|panicked at.*\n.*',r.stdout+r.stderr,re.M))[:3000]+(r.stderr[-300:] if not m else ''))
P=F=0
with ThreadPoolExecutor(3) as ex:
    for n,p,f,t in ex.map(run,todo):
        P+=p;F+=f
        if f: print('FALLA',n,f,t,flush=True)
print('pasan',P,'fallan',F,'programas',len(todo))
~~~

## `v18/uno.sh`

Una partida nueva sin ventana. Todo lo demás se apoya en este.

~~~bash
# uno.sh <name> <ms> <frames> <input file> [extra args]: one Apocalypse game in its own cache
S=@T@; J=@PZ@/local/juego; N=$1; MS=$2; FR=$3; IN=$4; shift 4
mkdir -p $S/c_$N; [ -d $S/c_$N/mods ] || cp -r $S/ca/. $S/c_$N/; rm -rf $S/c_$N/Saves
PZ_HEADLESS_VIEW=${VI:-all} PZ_HEADLESS_TIMES=${TI:-} PZ_HEADLESS_MS=$MS PZ_HEADLESS_TRACE=${TR:-10} PZ_HEADLESS_LUA=${LUA:-$S/v21/casa.lua} PZ_HEADLESS_INPUT=$IN timeout ${TO:-100} env LD_PRELOAD=${PRE:-} PROF_OUT=@T@/prof_$N.txt ${BIN:-$S/pz21g} --game-dir $J --cache-dir $S/c_$N --headless-frames $FR --new-game a1 --game-mode Apocalypse --map 'Muldraugh, KY' --spawn ${SP:-10615,9400,0} "$@" --png $S/$N.png > $S/run_$N.log 2>&1; echo "exit $?" >> $S/run_$N.log
~~~

## `v18/caza.sh`

Rendimiento: una horda que persigue al jugador. Sin nada más en marcha.

~~~bash
# caza.sh <bin> <name> <5000|1000> : frame parts while a horde comes; alone on the machine
S=@T@
TI=400 LUA=$S/v18/caza_$3.lua SP=13250,1800,0 BIN=$S/$1 PROF_OUT= bash $S/v18/uno.sh $2 16 560 $S/inada.txt
grep -E "frame parts|panicked" $S/run_$2.log | tail -3 | cut -c1-700
~~~

## `v18/caza_5000.lua`

La horda de `caza.sh`.

~~~lua
-- 5000 zombies that all come after the player: a siren every few seconds
local n, made, want = 0, 0, 5000
Events.OnTick.Add(function()
    n = n + 1
    local p = getPlayer()
    if n == 2 then p:setGodMod(true); p:setInvisible(false) end
    if n == 3 then local w = getPlayerInfoPanel(0); if w and w:isVisible() then w:close() end end
    if n >= 4 and made < want then
        for k = 1, 40 do
            if made >= want then break end
            local a, r = made * 0.61803 * 6.28318 / 10, 6 + 52 * math.sqrt((made % 9973) / 9973)
            addZombiesInOutfit(math.floor(p:getX() + math.cos(a) * r), math.floor(p:getY() + math.sin(a) * r), 0, 10, nil, 50)
            made = made + 10
        end
    end
    if n == 58 or n == 64 then addSound(p, math.floor(p:getX()), math.floor(p:getY()), 0, 120, 120) end
    if n == 420 then print("PERFIL") end
    if n == 540 then print("BASTA") end
    if n % 20 == 0 and n < 130 or n == 281 then print("MASA n="..n.." hechos "..made.." zombis "..getCell():getZombieList():size()) end
end)
~~~

## `v18/perfil.py`

Resume lo que apunta el perfilador.

~~~python
# perfil.py <bin> <prof.txt> [n]: self and inclusive time by function
import sys,subprocess,collections,bisect,re
b,p=sys.argv[1:3]; N=int(sys.argv[3]) if len(sys.argv)>3 else 30
syms=[]
for l in subprocess.run(['nm','-C','--defined-only',b],capture_output=True,text=True).stdout.splitlines():
    a=l.split(' ',2)
    if len(a)==3 and a[1] in 'tTwW': syms.append((int(a[0],16),re.sub(r'::h[0-9a-f]{16}$','',a[2])))
syms.sort(); ad=[s[0] for s in syms]
def name(x):
    i=bisect.bisect_right(ad,x)-1
    return syms[i][1] if 0<=i and x-ad[i]<200000 else '?'
self_=collections.Counter(); inc=collections.Counter(); t=0
for l in open(p):
    f=[int(x,16) for x in l.split() if not x.startswith('-')]
    if not f: continue
    t+=1; ns=[name(x) for x in f[1:]] or ['?']   # f[0]: the signal frame
    self_[ns[0]]+=1
    for n in set(ns): inc[n]+=1
print(t,'samples'); print('-- self')
for n,c in self_.most_common(N): print('%5.1f %% %s'%(100*c/t,n[:150]))
print('-- inclusive')
for n,c in inc.most_common(N): print('%5.1f %% %s'%(100*c/t,n[:150]))
~~~

## `bar/prof21m.c`

El perfilador: una muestra por ms entre que el juego escribe «PERFIL» y «BASTA».

~~~c
#define _GNU_SOURCE
#include <execinfo.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <sys/syscall.h>
#define MAXS 60000
#define DEPTH 48
static void *stacks[MAXS][DEPTH]; static unsigned char len[MAXS]; static volatile int n, on_;
static timer_t timer;
static void out(void);
static void on(int s, siginfo_t *i, void *u) { if (getenv("PROF_MAX") && n > atoi(getenv("PROF_MAX"))) { on_ = 0; out(); _exit(9); } int k = n; if (on_ && k < MAXS) { len[k] = backtrace(stacks[k], DEPTH); n = k + 1; } }
static void out(void) {
  struct itimerspec z; memset(&z, 0, sizeof z); timer_settime(timer, 0, &z, 0);
  FILE *f = fopen(getenv("PROF_OUT"), "w"); if (!f) return;
  FILE *m = fopen("/proc/self/maps", "r"); char l[512]; unsigned long base = 0;
  while (fgets(l, sizeof l, m)) if (strstr(l, "/pz21")) { base = strtoul(l, 0, 16); break; }
  /* MAPAS */ { char p[400]; snprintf(p, 400, "%s.maps", getenv("PROF_OUT")); FILE *q = fopen(p, "w"); rewind(m); while (fgets(l, sizeof l, m)) { unsigned long a, b; char x[8]; if (sscanf(l, "%lx-%lx %7s", &a, &b, x) == 3 && x[2] == 'x') { char *s = strrchr(l, '/'); fprintf(q, "%lx %lx %s", a - base, b - base, s ? s + 1 : "jit\n"); } } fclose(q); }
  int from = getenv("PROF_FROM") ? atoi(getenv("PROF_FROM")) : 0;
  for (int k = from; k < n; k++) { for (int d = 2; d < len[k]; d++) fprintf(f, "%lx ", (unsigned long)stacks[k][d] - base); fputc('\n', f); }
  fclose(f);
}
__attribute__((constructor)) static void start(void) {
  if (!getenv("PROF_OUT")) return; char exe[300]; int r = readlink("/proc/self/exe", exe, 299); if (r < 0) return; exe[r] = 0; if (!strstr(exe, "pz21")) return;
  void *w[4]; backtrace(w, 4);
  struct sigaction a; memset(&a, 0, sizeof a); a.sa_sigaction = on; a.sa_flags = SA_SIGINFO | SA_RESTART; sigaction(SIGPROF, &a, 0);
  struct sigevent e; memset(&e, 0, sizeof e); e.sigev_notify = SIGEV_THREAD_ID; e.sigev_signo = SIGPROF; e._sigev_un._tid = syscall(SYS_gettid);
  timer_create(CLOCK_MONOTONIC, &e, &timer);
  struct itimerspec t = {{0, 1000000}, {0, 1000000}}; timer_settime(timer, 0, &t, 0);
  atexit(out);
}
#include <dlfcn.h>
ssize_t write(int fd, const void *b, size_t c) {
  static ssize_t (*real)(int, const void *, size_t); if (!real) real = dlsym(RTLD_NEXT, "write");
  if (c >= 6 && fd < 3 && memmem(b, c, "PERFIL", 6)) { n = 0; on_ = 1; } if (c >= 6 && fd < 3 && memmem(b, c, "BASTA", 5)) on_ = 0;
  return real(fd, b, c);
}
~~~

## `v21/vel.py`

Mide a cuántas casillas por segundo anda, corre, esprinta y va agachado el jugador.

~~~python
# vel.py <bin> <ms>: speeds of the player (walk, run, sprint, sneak, aim) and of zombies at that frame time
import subprocess,sys,os,re
S='@T@/'
b,ms=sys.argv[1],float(sys.argv[2]); sp=sys.argv[3] if len(sys.argv)>3 else '10615,9400,0'
f=lambda t:int(round(t*1000/ms))
seg=[('anda',0.5,3.5,[32]),('corre',3.5,7.0,[32,42]),('esprinta',7.0,10.5,[32,56]),('agachado',11.0,14.0,[32]),('fin',14.0,14.5,[])]
inp=[]; 
for n,a,z,ks in seg:
    if n=='agachado': inp+= [(f(10.7),'46 down'),(f(10.75),'46 up')]
    for k in ks: inp+=[(f(a),'%d down'%k),(f(z)-1,'%d up'%k)]
inp.sort(key=lambda x:x[0])
open(S+'v21/vel_%g.txt'%ms,'w').write('\n'.join('%d %s'%x for x in inp)+'\n')
lua='''getCore():setOptionShowSurvivalGuide(false)
local n,mark = 0,{}
local seg = {%s}
Events.OnTick.Add(function()
  n = n + 1
  local p = getPlayer()
  if n == 2 then p:setGodMod(true); p:setInvisible(true) end
  for i,s in ipairs(seg) do
    if n == s[2] then mark[i] = {p:getX(), p:getY()} end
    if n == s[3] then local d = math.sqrt((p:getX()-mark[i][1])^2 + (p:getY()-mark[i][2])^2); print("VEL "..s[1].." "..(d / ((s[3]-s[2]) * %g / 1000)).." WalkSpeed "..tostring(p:getVariableString("WalkSpeed")).." run "..tostring(p:isRunning()).." spr "..tostring(p:isSprinting()).." sneak "..tostring(p:isSneaking())) end
  end
end)
'''%(','.join('{"%s",%d,%d}'%(n,f(a+1.2),f(z-0.3)) for n,a,z,k in seg if n!='fin'),ms)
open(S+'v21/vel_%g.lua'%ms,'w').write(lua)
e=dict(os.environ,LUA=S+'v21/vel_%g.lua'%ms,BIN=S+b,SP=sp,TO='170',TR='')
subprocess.run(['bash',S+'v18/uno.sh','vel%g_%s'%(ms,b),'%g'%ms,str(f(14.6)),S+'v21/vel_%g.txt'%ms],env=e)
for l in open(S+'run_vel%g_%s.log'%(ms,b),errors='replace'):
    if 'VEL ' in l or l.startswith('exit'): print(ms,l.strip()[:200])
~~~

## `v21/casa.sh`

Una captura de pie en un sitio del mapa.

~~~bash
# casa.sh <bin> <name> <x,y,z> [wheel steps]: a capture standing somewhere
S=@T@; B=$1; N=$2; P=$3; W=${4:--1}
{ echo "5 mouse 1100 600"; for i in 1 2 3 4; do echo "$((8+i*3)) wheel $W"; done; echo "75 png $S/v21/$N.png"; } > $S/v21/casa_$N.txt
LUA=$S/v21/casa.lua BIN=$S/$B TR=40 TO=90 SP=$P bash $S/v18/uno.sh c_$N 33 77 $S/v21/casa_$N.txt
grep "SITIO\|^exit" $S/run_c_$N.log | tail -2
~~~

## `v21/casa.lua`

La usa `casa.sh`.

~~~lua
getCore():setOptionShowSurvivalGuide(false)
local n=0
Events.OnTick.Add(function() n=n+1; local p=getPlayer()
 if n==2 then p:setGodMod(true); p:setInvisible(true); getGameTime():setTimeOfDay(13); getClimateManager():getClimateFloat(3) end
 if n==3 then local w=getPlayerInfoPanel(0); if w and w:isVisible() then w:close() end end
 if n==30 or n==70 then local s=p:getCurrentSquare(); print("SITIO "..p:getX()..","..p:getY().." cuarto "..tostring(s and s:getRoom() and s:getRoom():getName()).." zoom "..getCore():getZoom(0)) end
end)
~~~

## `bar/uno.sh`

Un barrido en su partida.

~~~bash
# uno.sh <name> <lua> <frames> : a sweep in its own game; prints what failed
S=@T@; printf '' > $S/bar/nada.txt
LUA=$S/bar/$2.lua BIN=${BIN:-$S/pz21g} TO=${TO:-110} bash $S/v18/uno.sh bar_$1 16 $3 $S/bar/nada.txt
~~~

## `bar/base.lua`

Lo común de los barridos: va delante de los que acaban en `_`.

~~~lua
getCore():setOptionShowSurvivalGuide(false)
seen = {}
function T(que, f, ...)
  local t0=getTimestampMs()
  local r = {pcall(f, ...)}
  local dt=getTimestampMs()-t0; if dt>150 then print("BARRIDO LENTO "..dt.." ms "..que) end
  if r[1] then return r[2] end
  local e = tostring(r[2]) .. " " .. tostring(r[3] or "")
  local c = string.sub(e, 1, 420)
  seen[c] = (seen[c] or 0) + 1
  if seen[c] == 1 then print("BARRIDO FALLO ["..que.."] "..c) end
end
hechas, ops = {}, 0
function opciones(menu, item, prof, no)
  if not menu or not menu.options then return end
  for i=1,menu.numOptions-1 do
    local o = menu.options[i]
    if o and o.name then
      local name = tostring(o.name)
      if o.subOption and prof < 4 then opciones(menu:getSubMenu(o.subOption), item, prof+1, no) end
      if o.toolTip then T("ayuda "..name, function() o.toolTip:prerender(); o.toolTip:render() end) end
      if o.onSelect and not o.notAvailable and (hechas[name] or 0) < 2 and not (no and no[name]) then
        hechas[name] = (hechas[name] or 0) + 1; ops = ops + 1
        T("opcion "..name.." de "..tostring(item), o.onSelect, o.target, o.param1, o.param2, o.param3, o.param4, o.param5, o.param6, o.param7, o.param8, o.param9, o.param10)
      end
    end
  end
end
function cierra()
  local ui=UIManager.getUI(); for i=ui:size()-1,0,-1 do local w=ui:get(i); local t=w and w:getTable(); local y=t and t.Type
    if y and (y=="ISModalDialog" or y=="ISTextBox" or y=="ISModalRichText" or y=="ISCollapsableWindow" or string.find(y,"Dialog") or string.find(y,"Window") and y~="ISCharacterInfoWindow") then T("quitar "..y, function() if t.close then t:close() else t:removeFromUIManager() end end) end end
end
function fin(q) local c=0; for _ in pairs(hechas) do c=c+1 end; print("BARRIDO FIN "..q.." opciones "..ops.." nombres "..c); for e,v in pairs(seen) do print("BARRIDO TOTAL "..v.." "..string.sub(e,1,260)) end end
~~~

## `bar/mapa.lua`

Abre el mapa del mundo.

~~~lua
getCore():setOptionShowSurvivalGuide(false)
local n=0
Events.OnTickEvenPaused.Add(function() n=n+1
 if n==2 then getGameTime():setTimeOfDay(13) end
 if n==3 then local w=getPlayerInfoPanel(0); if w and w:isVisible() then w:close() end end
 if n==19 then print("PERFIL") end
 if n==20 then local t=getTimestampMs(); print("ABRE "..tostring(pcall(ISWorldMap.ShowWorldMap,0))); print("MS "..(getTimestampMs()-t)) end
end)
~~~

## `bar/ventanas_.lua`

Abre todas las ventanas y pulsa todas las teclas.

~~~lua
local n, k, cosas = 0, 0, {}
local function V(q, f) cosas[#cosas+1] = {q, f} end
local p
local function info(v) V("ficha "..v, function() v=xpSystemText[v]; getPlayerInfoPanel(0):setVisible(true); getPlayerInfoPanel(0):toggleView(v) ; getPlayerInfoPanel(0):setVisible(true) end) end
info("info"); info("skills"); info("health"); info("protection"); info("clothingIns")
V("artesania", function() ISEntityUI.OpenHandcraftWindow(p, nil) end)
V("construir", function() ISEntityUI.OpenBuildWindow(p, nil, "*") end)
V("mapa", function() ISWorldMap.ShowWorldMap(0) end)
V("mapa simbolos", function() local m=ISWorldMap_instance; if m and m.onToggleSymbols then m:onToggleSymbols() elseif m and m.symbolsUI then m.symbolsUI:setVisible(true) end end)
V("mapa fuera", function() ISWorldMap.HideWorldMap(0); setGameSpeed(1) end)
V("minimapa", function() ISMiniMap.ToggleMiniMap(0) end)
V("busqueda", function() ISSearchWindow.toggleWindow(p) end)
V("literatura", function() local u=ISLiteratureUI:new(100,100,500,500,p,nil); u:initialise(); u:addToUIManager() end)
V("ejercicio", function() local u=ISFitnessUI:new(100,100,600,400,p,p:getCurrentSquare()); u:initialise(); u:addToUIManager() end)
V("maquillaje", function() local it=instanceItem("Base.MakeupEyeshadow"); p:getInventory():AddItem(it); local u=ISMakeUpUI:new(100,100,it,p); u:initialise(); u:addToUIManager() end)
V("dormir", function() local u=ISSleepDialog:new(100,100,250,120,"Dormir",p); u:initialise(); u:addToUIManager() end)
V("diario", function() local it=instanceItem("Base.Notebook"); p:getInventory():AddItem(it); local u=ISUIWriteJournal:new(100,100,400,300,nil,function() end,p,it,"hola","titulo",20,true,3); u:initialise(); u:addToUIManager() end)
V("despertador", function() local it=instanceItem("Base.AlarmClock2"); p:getInventory():AddItem(it); local u=ISAlarmClockDialog:new(100,100,230,180,0,it); u:initialise(); u:addToUIManager() end)
V("gestos", function() local u=ISEmoteRadialMenu:new(p); u:fillMenu() end)
V("gestos ui", function() local u=ISUIEmoteConfig:new(0,0,p); u:initialise(); u:addToUIManager() end)
V("radial arma", function() local it=instanceItem("Base.Pistol"); p:getInventory():AddItem(it); p:setPrimaryHandItem(it); local u=ISFirearmRadialMenu:new(p); u:fillMenu() end)
V("radial luz", function() local u=ISLightSourceRadialMenu:new(p); u:fillMenu() end)
V("walkie", function() local it=instanceItem("Base.WalkieTalkie3"); p:getInventory():AddItem(it); ISRadioWindow.activate(p, it) end)
V("fluido", function() local it=instanceItem("Base.WaterBottle"); p:getInventory():AddItem(it); ISFluidInfoUI.OpenPanel(p, it:getFluidContainer()) end)
V("trasvase", function() local it=instanceItem("Base.WaterBottle"); p:getInventory():AddItem(it); ISFluidTransferUI.OpenPanel(p, it:getFluidContainer()) end)
V("medico", function() p:getBodyDamage():getBodyPart(BodyPartType.Hand_L):setScratched(true,true); p:getBodyDamage():getBodyPart(BodyPartType.Torso_Upper):SetBitten(true); getPlayerInfoPanel(0):toggleView(xpSystemText.health); getPlayerInfoPanel(0):setVisible(true) end)
V("cuerpo menu", function() local h=getPlayerInfoPanel(0).healthView or getPlayerInfoPanel(0).panel; end)
V("temporizador", function() local u=ISBombTimerDialog:new(100,100,280,130,"tiempo",10,p,nil,function() end); u:initialise(); u:addToUIManager() end)
V("candado", function() local u=ISDigitalCode:new(0,0,230,120,nil,function() end,p,instanceItem("Base.CombinationPadlock"),nil,true); u:initialise(); u:addToUIManager() end)
V("zonas", function() ISDesignationZonePanel.toggleZoneUI(0) end)
V("muebles", function() ISMoveableCursor.setMoveableMode = ISMoveableCursor.setMoveableMode; local m=ISMoveableCursor:new(p); getCell():setDrag(m, 0); m:setMoveableMode("pickup") end)
V("muebles fuera", function() getCell():setDrag(nil,0) end)
V("pausa", function() if MainScreen.instance then MainScreen.instance:setVisible(true) end end)
V("opciones", function() MainScreen.instance.mainOptions:setVisible(true, nil) end)
V("opciones fuera", function() MainScreen.instance.mainOptions:setVisible(false); MainScreen.instance:setVisible(false); setGameSpeed(1) end)
V("pesca", function() local it=instanceItem("Base.FishingRod"); p:getInventory():AddItem(it); p:setPrimaryHandItem(it) end)
V("menu vacio", function() local m=ISInventoryPaneContextMenu.createMenuNoItems(0,false,100,100); opciones(m,"vacio",0) end)
V("quitar todo", function() p:setPrimaryHandItem(nil); cierra() end)
local teclas
Events.OnTickEvenPaused.Add(function() n=n+1; p=getPlayer()
 if n==2 then p:setGodMod(true); p:setInvisible(true); getGameTime():setTimeOfDay(13); T("instantaneo", function() p:setTimedActionInstantCheat(true) end) end
 if n<6 or n%8~=0 then return end
 k=k+1
 local c=cosas[k]
 if c then print("BARRIDO ABRE "..c[1]); T(c[1], c[2]); if k%6==0 then T("cierra", cierra) end return end
 if not teclas then teclas={}; for _,b in ipairs(keyBinding) do if b.key and b.key>0 and not string.find(b.value,"%[") then local q=getCore():getKey(b.value); if q and q>0 and b.value~="Toggle UI" and b.value~="Main Menu" and b.value~="Pause" then teclas[#teclas+1]={b.value,q} end end end print("BARRIDO teclas "..#teclas) end
 local t=teclas[k-#cosas]
 if t then T("tecla "..t[1], triggerEvent, "OnKeyStartPressed", t[2]); T("tecla "..t[1], triggerEvent, "OnKeyKeepPressed", t[2]); T("tecla "..t[1], triggerEvent, "OnKeyPressed", t[2]); if k%6==0 then T("cierra", cierra) end return end
 if k==#cosas+#teclas+1 then fin("ventanas") end
end)
~~~

## `bar/objetos.lua`

Crea cada objeto del juego, lo mete en la mochila, saca su ayuda y prueba cada opción de su menú. `PARTE=0` o `PARTE=1` delante hace una mitad.

~~~lua
getCore():setOptionShowSurvivalGuide(false)
local n, k, all, seen, hechas, ops = 0, 0, nil, {}, {}, 0
local tt={}
local function T(que, f, ...)
  local t0=getTimestampMs()
  local r = {pcall(f, ...)}
  local dt=getTimestampMs()-t0; local w=string.match(que,"^%S+"); tt[w]=(tt[w] or 0)+dt; if dt>40 then print("BARRIDO LENTO "..dt.." ms "..que) end
  if r[1] then return r[2] end
  local e = tostring(r[2]) .. " " .. tostring(r[3] or "")
  local c = string.sub(e, 1, 420)
  seen[c] = (seen[c] or 0) + 1
  if seen[c] == 1 then print("BARRIDO FALLO ["..que.."] "..c) end
end
BT = T
local PASO = 2; k = PARTE or 0
local function opciones(menu, item, prof)
  if not menu or not menu.options then return end
  for i=1,menu.numOptions-1 do
    local o = menu.options[i]
    if o and o.name then
      local name = tostring(o.name)
      if o.subOption and prof < 3 then opciones(menu:getSubMenu(o.subOption), item, prof+1) end
      if o.toolTip then T("ayuda "..name, function() o.toolTip:prerender(); o.toolTip:render() end) end
      if o.onMouseOverOption then end
      if o.onSelect and not o.notAvailable and (hechas[name] or 0) < 2 and name ~= getText("ContextMenu_Drop") then
        hechas[name] = (hechas[name] or 0) + 1; ops = ops + 1
        T("opcion "..name.." de "..tostring(item), o.onSelect, o.target, o.param1, o.param2, o.param3, o.param4, o.param5, o.param6, o.param7, o.param8, o.param9, o.param10)
      end
    end
  end
end
Events.OnTick.Add(function() n=n+1; local p=getPlayer()
 if n==2 then p:setGodMod(true); p:setInvisible(true); getGameTime():setTimeOfDay(13); T("instantaneo", function() p:setTimedActionInstantCheat(true) end) end
 if n==3 then local w=getPlayerInfoPanel(0); if w and w:isVisible() then w:close() end; all=getScriptManager():getAllItems(); print("BARRIDO "..all:size().." tipos") end
 if n<5 or not all then return end
 if n%6 ~= 0 then return end
 local inv=p:getInventory()
 for j=1,14 do
  if k >= all:size() then
    if k < 100000 then k = 200000; local c=0; for _ in pairs(hechas) do c=c+1 end; print("BARRIDO FIN "..n.." opciones "..ops.." nombres "..c)
      for e,v in pairs(seen) do print("BARRIDO TOTAL "..v.." "..string.sub(e,1,260)) end end
    return
  end
  local si = all:get(k); k = k + PASO
  local ft = si:getFullName()
  if not si:getObsolete() and not si:isHidden() then
    local it = T("crear "..ft, instanceItem, ft)
    if it then
      T("meter "..ft, function() inv:AddItem(it) end)
      T("ayuda de "..ft, function() local tt=ISToolTipInv:new(it); tt:initialise(); tt:setOwner(getPlayerInventory(0)); tt:setCharacter(p); tt.followMouse=false; tt:prerender(); tt:render() end)
      local m = T("menu de "..ft, ISInventoryPaneContextMenu.createMenu, 0, true, {it}, 100, 100)
      if m then opciones(m, ft, 0); T("cerrar", function() m:hideAndChildren() end) end
    end
  end
 end
  if n%60==0 then local o=""; for a,b in pairs(tt) do o=o..a.."="..b.." " end; print("BARRIDO TIEMPOS "..n.." k "..k.." "..o) end
 -- lo que haya quedado abierto
 if n%60==0 then
   ISTimedActionQueue.clear(p)
   T("vaciar", function() inv:clear(); p:clearWornItems(); p:setPrimaryHandItem(nil); p:setSecondaryHandItem(nil) end)
   local ui=UIManager.getUI(); for i=ui:size()-1,0,-1 do local w=ui:get(i); local t=w:getTable(); if t and (t.Type=="ISModalDialog" or t.Type=="ISTextBox" or t.Type=="ISModalRichText" or t.Type=="ISCollapsableWindow") then T("quitar", function() t:removeFromUIManager() end) end end
 end
end)
~~~

## `bar/suelo_.lua`

Suelta cada objeto del juego al suelo y lo quita.

~~~lua
local n, k, all, p, quitar = 0, 0, nil, nil, {}
Events.OnTick.Add(function() n=n+1; p=getPlayer()
 if n==2 then p:setGodMod(true); p:setInvisible(true); getGameTime():setTimeOfDay(13); all=getScriptManager():getAllItems() end
 if n==3 then local w=getPlayerInfoPanel(0); if w and w:isVisible() then w:close() end end
 if n<5 or not all then return end
 for _,o in ipairs(quitar) do T("quitar "..o[2], function() local sq=o[1]:getSquare(); if sq then sq:transmitRemoveItemFromSquare(o[1]); o[1]:removeFromWorld(); o[1]:removeFromSquare() end end) end
 quitar={}
 local x,y=math.floor(p:getX()),math.floor(p:getY())
 for j=1,24 do
  if k>=all:size() then all=nil; fin("suelo") return end
  local si=all:get(k); k=k+1; local ft=si:getFullName()
  if not si:getObsolete() then
   local it=T("crear "..ft, instanceItem, ft)
   if it then
    if k%4==1 then T("romper", function() it:setCondition(0) end) elseif k%4==2 then T("gastar", function() it:setCondition(1) end) elseif k%4==3 then T("sangre", function() if it.setBloodLevel then it:setBloodLevel(1) end; if it:canBeActivated() then it:setActivated(true) end end) end
    local sq=getCell():getGridSquare(x+3+k%5,y+3+math.floor(k/5)%5,0)
    if sq then
      local w=T("soltar "..ft.." "..(k%4), function() return sq:AddWorldInventoryItem(it, 0.5, 0.5, 0) end)
      T("nombre "..ft, function() return it:getName() end)
      if it and it:getWorldItem() then quitar[#quitar+1]={it:getWorldItem(), ft} else print("BARRIDO FALLO [suelo] sin objeto del mundo "..ft) end
    end
   end
  end
 end
end)
~~~

## `bar/mundo_.lua`

Menú de clic derecho de todo lo que hay alrededor. Necesita `NO={}; SITIOS={{x,y,z},…}` delante.

~~~lua
local n, k, objs, p, visto = 0, 0, nil, nil, {}
local sitios = SITIOS
local s = 0
local function recoge()
  objs = {}; local cx,cy,cz=math.floor(p:getX()),math.floor(p:getY()),math.floor(p:getZ())
  for z=0,2 do for x=cx-45,cx+45 do for y=cy-45,cy+45 do local q=getCell():getGridSquare(x,y,z)
    if q then local o=q:getObjects(); for i=0,o:size()-1 do local b=o:get(i); local sp=b:getSprite() and b:getSprite():getName() or "?"
      local clave=b:getObjectName()..":"..tostring(sp); if not visto[clave] then visto[clave]=true; objs[#objs+1]={b,clave} end end
      local mv=q:getStaticMovingObjects(); for i=0,mv:size()-1 do objs[#objs+1]={mv:get(i),"quieto"} end
      local v=q:getVehicleContainer(); if v and not visto[v] then visto[v]=true; objs[#objs+1]={v,"coche"} end
      local wo=q:getWorldObjects(); if wo:size()>0 and not visto.suelo then objs[#objs+1]={wo:get(0),"suelo"} end
    end end end end
  print("BARRIDO sitio "..s.." cosas distintas "..#objs)
end
Events.OnTick.Add(function() n=n+1; p=getPlayer()
 if n==2 then p:setGodMod(true); p:setInvisible(true); p:setNoClip(true); getGameTime():setTimeOfDay(13); T("instantaneo", function() p:setTimedActionInstantCheat(true) end)
   for _,f in ipairs({"Base.Hammer","Base.Screwdriver","Base.Saw","Base.Wrench","Base.Crowbar","Base.BlowTorch","Base.WeldingMask","Base.WaterBottle","Base.BucketEmpty","Base.Shovel","Base.Lighter","Base.Sledgehammer","Base.Axe","Base.PetrolCan","Base.LightBulb","Base.Sheet","Base.Rope","Base.Nails","Base.Plank","Base.Battery","Base.CarBattery1","Base.HandAxe","Base.GardenSaw","Base.TrapMouse","Base.Tarp","Base.CampingTentKit2","Base.Newspaper","Base.PaintbucketEmpty","Base.Paintbrush"}) do local it=T("dar "..f, instanceItem, f); if it then p:getInventory():AddItem(it) end end end
 if n==3 then local w=getPlayerInfoPanel(0); if w and w:isVisible() then w:close() end end
 if n<20 or not sitios then return end
 if not objs then recoge(); k=0 return end
 if n%3~=0 then return end
 for j=1,6 do
  k=k+1; local o=objs[k]
  if not o then s=s+1; objs=nil; if sitios[s] then local q=sitios[s]; T("ir",function() p:teleportTo(q[1],q[2],q[3]) end) n=4 else sitios=nil; fin("mundo") end return end
  local m=T("menu de "..o[2], ISWorldObjectContextMenu.createMenu, 0, {o[1]}, 200, 200, false)
  if type(m)=="table" then opciones(m, o[2], 0, NO); T("cerrar", function() m:hideAndChildren() end) end
 end
 if n%30==0 then ISTimedActionQueue.clear(p); T("cierra", cierra); T("arrastre",function() getCell():setDrag(nil,0) end); p:setX(p:getX()) end
end)
~~~

## `v21/pares.py`

Qué funciones llama el Lua del juego y sobre qué variable.

~~~python
import re,os,json,collections
lua='@PZ@/local/juego/media/lua'
P=collections.defaultdict(lambda: collections.defaultdict(set))
for d,_,fs in os.walk(lua):
    if any(x in d for x in ('/Tests','/DebugUIs','/debug','Debug','/Tutorial')): continue
    for f in fs:
        if f.endswith('.lua') and 'Debug' not in f and 'Cheat' not in f:
            t=open(os.path.join(d,f),errors='replace').read()
            t=re.sub(r'--\[\[.*?\]\]','',t,flags=re.S); t=re.sub(r'--[^\n]*','',t)
            for m in re.finditer(r'([A-Za-z_][\w]*)(\(\s*[\w.]*\s*\))?:([A-Za-z_]\w*)\s*\(',t):
                P[m.group(1)][m.group(3)].add(os.path.join(d,f)[len(lua)+1:])
json.dump({r:{m:sorted(v) for m,v in ms.items()} for r,ms in P.items()},open('@T@/v21/pares.json','w'))
L=sorted(P,key=lambda r:-len(P[r]))
print(' '.join('%s:%d'%(r,len(P[r])) for r in L[:260]))
~~~

## `v21/censo2.py`

Con lo anterior y los stubs, prepara `bar/censo2.lua`.

~~~python
import re,os,json,glob
S='@T@'
P=json.load(open(S+'/v21/pares.json'))
sup={};own={}
for p in glob.glob(S+'/ref/umbrella/library/java/**/*.lua',recursive=True):
    t=open(p,errors='replace').read()
    m=re.search(r'^---@class ([\w.]+)\s*:?\s*([^\n]*)',t,re.M)
    if not m: continue
    n=m.group(1).split('.')[-1]
    sup[n]=[x.strip().split('<')[0].split('.')[-1] for x in m.group(2).split(',') if x.strip()]
    own[n]=set(re.findall(r'^function [_\w]+[:.](\w+)\(',t,re.M))
def chain(n,seen=None):
    seen=seen if seen is not None else set()
    if n in seen or n not in own: return seen
    seen.add(n)
    for s in sup[n]: chain(s,seen)
    return seen
def allm(n):
    r=set()
    for c in chain(n): r|=own[c]
    return r
# receiver variable -> instance names
W='character playerObj player chr _character char getPlayer getSpecificPlayer otherPlayer _player playerChar'.split()
G={
 'IsoPlayer':W,
 'item':'item testItem newItem _item items tool primary secondary primaryItem secondaryItem handItem invItem source target'.split(),
 'HandWeapon':'weapon gun item'.split(),'Clothing':'clothing item _clothing garment'.split(),'Food':'item food _food bait'.split(),'DrainableComboItem':'item drainable'.split(),
 'InventoryContainer':'item bag'.split(),'Literature':'item book literature'.split(),'Radio':'item radio'.split(),'Moveable':'item'.split(),'MapItem':'item map mapItem'.split(),
 'AnimalInventoryItem':['item'],'AlarmClock':['item','alarm'],
 'ItemContainer':'container playerInv inventory inv destContainer srcContainer _container cont itemContainer'.split(),
 'IsoGridSquare':'square sq _square gridSquare sq2 nsq adjacent getSquare getCurrentSquare getGridSquare testSq currentSquare square2'.split(),
 'BaseVehicle':'vehicle _vehicle getVehicle getNearVehicle towed'.split(),'VehiclePart':'part _part getPartById'.split(),
 'IsoDeadBody':'body corpse corpseBody deadBody carcass'.split(),
 'IsoZombie':'zombie zed'.split(),
 'IsoObject':'object obj o isoObject _object v'.split(),'IsoDoor':'door object obj'.split(),'IsoWindow':'window object'.split(),'IsoThumpable':'thumpable object obj'.split(),
 'IsoGenerator':'generator'.split(),'IsoStove':'stove oven microwave'.split(),'IsoLightSwitch':'light lightSwitch lamp'.split(),'IsoCurtain':['curtain'],
 'IsoWorldInventoryObject':'worldItem getWorldItem worldobject'.split(),'IsoBarbecue':['bbq'],'IsoFireplace':['fireplace'],
 'BodyDamage':'getBodyDamage bodyDamage'.split(),'BodyPart':'bodyPart _bodyPart getBodyPart'.split(),'Stats':'getStats stats'.split(),'XP':'getXp xp'.split(),
 'HumanVisual':'getHumanVisual visual humanVisual'.split(),'ItemVisual':'getVisual visual itemVisual'.split(),'SurvivorDesc':'getDescriptor desc'.split(),
 'Core':['getCore'],'IsoWorld':['getWorld'],'GameTime':['getGameTime','gameTime','gt'],'ClimateManager':['getClimateManager','climateManager','cm'],'IsoCell':['getCell','cell'],
 'Moodles':['getMoodles','moodles'],'Nutrition':['getNutrition','nutrition'],'Fitness':['getFitness','fitness'],
 'SoundManager':['getSoundManager'],'ScriptManager':['getScriptManager'],'CraftRecipe':['recipe','craftRecipe'],'Item':['scriptItem','getScriptItem','script','itemScript'],
 'VehicleScript':['script','getScript'],'PerkFactory$Perk':[], 'DeviceData':['deviceData','getDeviceData'],'FluidContainer':['fluidContainer','getFluidContainer','fluidCont'],
 'IsoSprite':['getSprite','sprite','spr'],'PropertyContainer':['getProperties','props','properties'],'Texture':['texture','tex','getTexture','icon','getTex'],
 'IsoAnimal':['animal','_animal'],'AnimalData':['getData','data'],'IsoHutch':['hutch'],'IsoFeedingTrough':['trough','feedingTrough'],'ZomboidRadio':['getZomboidRadio'],
 'HandcraftLogic':['logic'],'BuildLogic':['logic'],'BaseSoundEmitter':['getEmitter','emitter'],'CharacterSoundEmitter':['getEmitter','emitter'],
 'IsoBuilding':['getBuilding','building'],'BuildingDef':['getDef','def','buildingDef'],'IsoRoom':['getRoom','room'],'RoomDef':['getRoomDef','roomDef'],
 'WorldMapVisited':['getInstance'],'KnownBlockedEdges':[],
}
out=['local C={']
for cls,rs in G.items():
    base='InventoryItem' if cls=='item' else cls
    if base not in own: print('sin',cls); continue
    ms=allm(base)
    if cls in('IsoPlayer',): pass
    L={}
    for r in rs:
        for m,fs in P.get(r,{}).items():
            if m in ms: L.setdefault(m,set()).update(fs)
    if cls=='item':
        for r in rs:pass
    out.append('["%s"]={%s},'%(cls,','.join('"%s"'%m for m in sorted(L))))
    G[cls]=L
out.append('}\n')
json.dump({c:{m:sorted(v) for m,v in L.items()} for c,L in G.items() if isinstance(L,dict)},open(S+'/v21/censo2.json','w'))
open(S+'/bar/censo2.lua','w').write('\n'.join(out)+open(S+'/v21/censo2_.lua').read())
~~~

## `v21/censo2_.lua`

Mira en la partida qué funciones le faltan a cada clase.

~~~lua
getCore():setOptionShowSurvivalGuide(false)
local n=0
local I={}
local function mira(cls,o)
 for _,m in ipairs(C[cls] or {}) do
  local ok,v=pcall(function() return o[m] end)
  if not ok or v==nil then print("CENSO "..cls.." "..m) end
 end
end
Events.OnTick.Add(function() n=n+1; if n~=5 then return end
 local p=getPlayer()
 local function pon(k,f) local ok,v=pcall(f); if ok and v~=nil then I[k]=v end end
 pon("IsoPlayer",function() return p end)
 for k,ty in pairs({item="Base.Nails",HandWeapon="Base.Axe",Clothing="Base.Tshirt_DefaultTEXTURE",Food="Base.Apple",DrainableComboItem="Base.Thread",InventoryContainer="Base.Bag_Schoolbag",Literature="Base.Book",Radio="Base.RadioBlack",Moveable="Base.Mov_RedFridge",MapItem="Base.LouisvilleMap1",AlarmClock="Base.AlarmClock2",AnimalInventoryItem="Base.Animal"}) do pon(k,function() return instanceItem(ty) end) end
 pon("ItemContainer",function() return p:getInventory() end)
 pon("IsoGridSquare",function() return p:getCurrentSquare() end)
 local x,y=math.floor(p:getX()),math.floor(p:getY())
 pon("IsoZombie",function() return createZombie(x+4,y,0,nil,0,IsoDirections.S) end)
 pon("IsoDeadBody",function() local z=createZombie(x+4,y+1,0,nil,0,IsoDirections.S); return IsoDeadBody.new(z,false) end)
 local vs=getCell():getVehicles(); if vs and vs:size()>0 then local v=vs:get(0); I.BaseVehicle=v; pon("VehiclePart",function() return v:getPartByIndex(0) end); pon("VehicleScript",function() return v:getScript() end) end
 for dx=-40,40 do for dy=-40,40 do local sq=getCell():getGridSquare(x+dx,y+dy,0); if sq then
   local os=sq:getObjects()
   for i=0,os:size()-1 do local o=os:get(i)
     for _,k in ipairs({"IsoDoor","IsoWindow","IsoThumpable","IsoGenerator","IsoStove","IsoLightSwitch","IsoCurtain","IsoBarbecue","IsoFireplace","IsoHutch","IsoFeedingTrough"}) do if not I[k] and instanceof(o,k) then I[k]=o end end
     if not I.IsoObject then I.IsoObject=o end
   end
   if not I.IsoRoom and sq:getRoom() then I.IsoRoom=sq:getRoom(); pon("IsoBuilding",function() return sq:getBuilding() end); pon("BuildingDef",function() return sq:getBuilding():getDef() end); pon("RoomDef",function() return sq:getRoom():getRoomDef() end) end
 end end end
 pon("IsoWorldInventoryObject",function() local it=p:getCurrentSquare():AddWorldInventoryItem("Base.Hammer",0.5,0.5,0); return it:getWorldItem() end)
 pon("BodyDamage",function() return p:getBodyDamage() end); pon("BodyPart",function() return p:getBodyDamage():getBodyParts():get(0) end)
 pon("Stats",function() return p:getStats() end); pon("XP",function() return p:getXp() end); pon("HumanVisual",function() return p:getHumanVisual() end)
 pon("ItemVisual",function() return I.Clothing:getVisual() end); pon("SurvivorDesc",function() return p:getDescriptor() end); pon("Core",getCore); pon("IsoWorld",getWorld); pon("GameTime",getGameTime)
 pon("ClimateManager",getClimateManager); pon("IsoCell",getCell); pon("Moodles",function() return p:getMoodles() end); pon("Nutrition",function() return p:getNutrition() end); pon("Fitness",function() return p:getFitness() end)
 pon("SoundManager",getSoundManager); pon("ScriptManager",getScriptManager); pon("CraftRecipe",function() return getScriptManager():getAllCraftRecipes():get(0) end); pon("Item",function() return I.item:getScriptItem() end)
 pon("DeviceData",function() return I.Radio:getDeviceData() end); pon("FluidContainer",function() return instanceItem("Base.WaterBottle"):getFluidContainer() end)
 pon("IsoSprite",function() return I.IsoObject:getSprite() end); pon("PropertyContainer",function() return I.IsoObject:getProperties() end); pon("Texture",function() return I.item:getTex() end)
 pon("CharacterSoundEmitter",function() return p:getEmitter() end); pon("ZomboidRadio",getZomboidRadio)
 pon("HandcraftLogic",function() return HandcraftLogic.new(p,nil,nil) end); pon("BuildLogic",function() return BuildLogic.new(p,nil,nil) end)
 pon("IsoAnimal",function() local a=IsoAnimal.new(getCell(),x+3,y+3,0,"cow","angus"); return a end); if I.IsoAnimal then pon("AnimalData",function() return I.IsoAnimal:getData() end) end
 for k in pairs(C) do if I[k] then mira(k,I[k]) else print("CENSO_SIN "..k) end end
 print("BARRIDO FIN censo2")
end)
~~~

## `v21/muertas.py`

Funciones del motor que nadie llama.

~~~python
# pub functions that nobody calls outside tests
import re,os,collections
R='@PZ@/'; files=[]
for d in ('crates','launcher'):
    for b,ds,fs in os.walk(R+d):
        if 'target' in b.split('/'): continue
        for f in fs:
            if f.endswith('.rs'): files.append(os.path.join(b,f))
def is_test(p):
    r=p[len(R):]; return '/tests' in r or 'test' in os.path.basename(r) or '/examples/' in r or '/benches/' in r
def strip_tests(s):
    # cut `#[cfg(test)] mod x { … }`
    out=[];i=0
    for m in re.finditer(r'#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([a-z]+\))? )?mod \w+ \{',s):
        if m.start()<i: continue
        out.append(s[i:m.start()]); d=1;j=m.end()
        while j<len(s) and d: d+= {'{':1,'}':-1}.get(s[j],0); j+=1
        i=j
    out.append(s[i:]); return ''.join(out)
cnt=collections.Counter(); defs=[]
for p in files:
    if is_test(p): continue
    s=strip_tests(open(p,errors='replace').read())
    c=re.sub(r'//[^\n]*','',s)
    cnt.update(re.findall(r'\b[a-zA-Z_]\w*\b',c))
    for m in re.finditer(r'((?:[ \t]*///[^\n]*\n)*)(?:[ \t]*#\[[^\n]*\n)*[ \t]*pub(?:\([a-z]+\))? (?:const )?(?:unsafe )?fn (\w+)',s):
        defs.append((p[len(R):],s[:m.start(2)].count('\n')+1,m.group(2),' '.join(x.strip(' /\t') for x in m.group(1).split('\n')).strip()))
dc=collections.Counter(d[2] for d in defs)
n=0; by=collections.defaultdict(list)
for p,l,f,doc in defs:
    if cnt[f]<=dc[f] : by[p.split('/')[1]].append((p,l,f,doc)); n+=1
print(n)
import sys
for k in sorted(by,key=lambda k:-len(by[k])): print(k,len(by[k]))
with open(sys.argv[1],'w') as o:
    for k in sorted(by):
        for p,l,f,doc in by[k]: o.write('%s:%d %s — %s\n'%(p.replace('crates/',''),l,f,doc[:130]))
~~~
