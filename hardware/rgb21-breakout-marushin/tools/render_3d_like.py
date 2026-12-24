import re, math
import matplotlib
matplotlib.use('Agg')
import matplotlib.pyplot as plt
from mpl_toolkits.mplot3d.art3d import Poly3DCollection
p='/home/hatch/workspace/RetroCastX/hardware/rgb21-breakout-marushin/rgb21_breakout_marushin.kicad_pcb'
s=open(p).read()
edges=[(float(a),float(b),float(c),float(d)) for a,b,c,d in re.findall(r'\(gr_line \(start ([\d.]+) ([\d.]+)\) \(end ([\d.]+) ([\d.]+)\).*?Edge\.Cuts',s,re.S)]
# build polygons by chaining
polys=[]; used=[False]*len(edges)
for i,e in enumerate(edges):
 if used[i]: continue
 poly=[(e[0],e[1]),(e[2],e[3])]; used[i]=True
 for _ in range(100):
  found=False
  for j,f in enumerate(edges):
   if used[j]: continue
   if abs(f[0]-poly[-1][0])<.01 and abs(f[1]-poly[-1][1])<.01: poly.append((f[2],f[3])); used[j]=True; found=True; break
   if abs(f[2]-poly[-1][0])<.01 and abs(f[3]-poly[-1][1])<.01: poly.append((f[0],f[1])); used[j]=True; found=True; break
  if not found: break
 polys.append(poly)
print('polys',[(len(x),x[0]) for x in polys])
segs=[(float(a),float(b),float(c),float(d),l) for a,b,c,d,l in re.findall(r'\(segment \(start ([\d.-]+) ([\d.-]+)\) \(end ([\d.-]+) ([\d.-]+)\).*?\(layer "([FB]\.Cu)"\)',s,re.S)]
# pads: split footprints crudely
pads=[]
for m in re.finditer(r'\(footprint "[^"]+"(.*?)(?=\n\t\(footprint |\n\t\(segment |\Z)',s,re.S):
 blk=m.group(1); fm=re.search(r'\(at ([\d.-]+) ([\d.-]+)(?: ([\d.-]+))?\)',blk)
 if not fm: continue
 fx,fy=float(fm.group(1)),float(fm.group(2)); frot=float(fm.group(3) or 0)
 for pm in re.finditer(r'\(pad "[^"]*" \w+ \w+ \(at ([\d.-]+) ([\d.-]+)(?: ([\d.-]+))?\) \(size ([\d.]+) ([\d.]+)\).*?\(layers ([^)]*)\)',blk,re.S):
  lx,ly=float(pm.group(1)),float(pm.group(2)); prot=float(pm.group(3) or frot)
  w,h=float(pm.group(4)),float(pm.group(5)); layers=pm.group(6)
  a=math.radians(-frot); cx=fx+lx*math.cos(a)-ly*math.sin(a); cy=fy+lx*math.sin(a)+ly*math.cos(a)
  pads.append((cx,cy,w,h,prot,layers))
print('segs',len(segs),'pads',len(pads))
fig=plt.figure(figsize=(14,7)); ax=fig.add_subplot(111,projection='3d')
for poly in polys:
 if len(poly)<3: continue
 top=[(x,-y,1.0) for x,y in poly]; bot=[(x,-y,0) for x,y in poly]
 ax.add_collection3d(Poly3DCollection([top],facecolor='#14532d',edgecolor='#052e16',alpha=.55))
 ax.add_collection3d(Poly3DCollection([bot],facecolor='#0b3d20',alpha=.9))
 for i in range(len(poly)-1):
  x1,y1=poly[i]; x2,y2=poly[i+1]
  ax.add_collection3d(Poly3DCollection([[(x1,-y1,0),(x2,-y2,0),(x2,-y2,1),(x1,-y1,1)]],facecolor='#166534',alpha=.9))
for x1,y1,x2,y2,l in segs:
 z=1.02 if l=='F.Cu' else -0.02; c='#f59e0b' if l=='F.Cu' else '#38bdf8'
 ax.plot([x1,x2],[-y1,-y2],[z,z],color=c,lw=1.2)
for cx,cy,w,h,rot,layers in pads:
 z=1.04 if 'F.Cu' in layers else -0.04
 a=math.radians(rot); pts=[]
 for dx,dy in [(-w/2,-h/2),(w/2,-h/2),(w/2,h/2),(-w/2,h/2)]:
  pts.append((cx+dx*math.cos(a)-dy*math.sin(a),-(cy+dx*math.sin(a)+dy*math.cos(a)),z))
 ax.add_collection3d(Poly3DCollection([pts],facecolor='#fbbf24',edgecolor='#92400e',lw=.3))
ax.set_xlim(95,200); ax.set_ylim(-130,-95); ax.set_zlim(-2,4); ax.set_box_aspect((105,35,6)); ax.view_init(elev=38,azim=-55); ax.axis('off')
ax.set_title('rgb21-breakout-marushin 3D-like preview (not KiCad render)\nF.Cu orange / B.Cu blue, pads gold',fontsize=11)
plt.tight_layout(); plt.savefig('/home/hatch/workspace/preview-3d-like.png',dpi=180,bbox_inches='tight')
print('saved')
