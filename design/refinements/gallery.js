let filter=0
const visible=()=>studies.filter(s=>short?faves.includes(s.id):!filter||filter===(s.aperture?1:2))
const star=i=>btn('star:'+i,icon('star'),faves.includes(i)?'fav':'','Shortlist '+studies[i-1].code)
const wrap=s=>'<div class="wrap">'+frame(s)+'</div>'
const device=()=>kb()?'K95 RGB Platinum':'Sensei 310'
const title=()=>['Lighting','Sensitivity','Mouse buttons','Key bindings','Lighting'][page]
const icons=['light','dpi','click','keyboard','light']
function navigation(st,w,h){
 let narrow=w<120, vertical=h>140
 if([12,13,18].includes(st.id))return btn('tasks',title()+icon('down'),'task-title')
 let tabs=kb()?[3,4]:[0,1,2]
 return (vertical&&!narrow?'<small>Configure</small>':'')+tabs.map(q=>{
 let text=['Lighting','Sensitivity','Buttons','Bindings','Lighting'][q]
 return btn('page:'+q,(st.aperture?icon(icons[q]):'')+(narrow?'':text),q===page?'chosen':'',text)
 }).join('')
}
function devices(st,w,h){
 let thin=w<120,side=h>135
 if(!st.aperture||[2,6,10].includes(st.id))return btn('devices',icon(kb()?'keyboard':'mouse')+device()+icon('down'))
 return (side&&!thin?'<small>Devices</small>':'')+[0,3].map((q,j)=>{
 let name=j?(side?'K95 RGB':'K95 RGB Platinum'):'Sensei 310'
 return btn('page:'+q,icon(j?'keyboard':'mouse')+(thin?'':name),kb()===!!j?'chosen':'',name)
 }).join('')
}
function targets(x){
 if(page===3)return row('<small>Source key</small>'+select('key',keys.map((_,j)=>keyName(j)),x.key))
 if(page===2)return row('<small>Button</small>'+select('part',parts,x.button))
 if(page===1)return row('<small>Preset</small><div class="segments">'+x.draft.dpi.map((_,j)=>btn('part:'+j,j+1,x.stage===j?'chosen':'')).join('')+'</div>')
 if(page===4)return row('<span>All keys</span><i class="dot" style="background:'+x.draft.lights[2]+'"></i>')
 return '<div class="segments">'+['Logo','Wheel'].map((l,j)=>btn('part:'+j,'<i class="dot" style="background:'+x.draft.lights[j]+'"></i>'+l,x.zone===j?'chosen':'')).join('')+'</div>'+btn('toggle','<i class="switch '+(x.draft.enabled?'on':'')+'"></i>','power','Toggle lighting')
}
function mixer(x,mode){
 let c=x.draft.lights[zone(x)],rgb=c.slice(1).match(/../g).map(v=>parseInt(v,16))
 let sliders=rgb.map((v,j)=>'<label>'+'RGB'[j]+'<input type="range" data-rgb="'+j+'" aria-label="'+'RGB'[j]+'" style="--channel:'+['#fc706d','#64eaa2','#659cff'][j]+'" max="255" value="'+v+'"><output>'+v+'</output></label>').join('')
 let canvas=['bars','sample','samples'].includes(mode)?'':'<canvas width="440" height="'+(['wheel','ring'].includes(mode)?440:180)+'" aria-label="Pick colour"></canvas>'
 if(mode==='samples')canvas='<div class="samples">'+Array.from({length:36},(_,j)=>btn('tile:'+j,'<i style="background:hsl('+j%12*30+' 85% '+[75,57,38][Math.floor(j/12)]+'%)"></i>','','Colour '+(j+1))).join('')+'</div>'
 return '<div class="mix '+mode+'">'+canvas+'<div class="value"><input aria-label="Colour picker" type="color" value="'+c+'"><input aria-label="Hex colour" class="hex" maxlength="7" value="'+c+'"></div><div class="sliders">'+sliders+'</div></div>'
}
function paint(canvas){
 let ctx=canvas.getContext('2d'),mode=canvas.parentElement.classList[1],w=canvas.width,h=canvas.height
 let round=w===h
 let grad=round?ctx.createConicGradient(-Math.PI/2,w/2,h/2):ctx.createLinearGradient(0,0,w,0)
 for(let i=0;i<=6;i++)grad.addColorStop(i/6,'hsl('+i*60+' 94% 57%)')
 ctx.fillStyle=grad;ctx.fillRect(0,0,w,h)
 if(mode==='strip')return
 let fade=round?ctx.createRadialGradient(w/2,h/2,0,w/2,h/2,w/2):ctx.createLinearGradient(0,0,0,h)
 fade.addColorStop(0,'#fff');fade.addColorStop(round?1:.52,'#ffffff00')
 if(!round){fade.addColorStop(.53,'#00000000');fade.addColorStop(1,'#000')}
 ctx.fillStyle=fade;ctx.fillRect(0,0,w,h)
 if(mode==='ring'){
 ctx.globalCompositeOperation='destination-out';ctx.beginPath();ctx.arc(w/2,h/2,w*.38,0,Math.PI*2);ctx.fillStyle='#000';ctx.fill()
 }
}
function editor(st,x,w,h){
 let content=edit(x,st.mode)
 if(h<288||light())return content
 if(page===1){
  const maximum=Math.max(...x.draft.dpi)
  return '<div class="task-body">'+content+'<div class="preset-chart">'+x.draft.dpi.map((value,j)=>btn('part:'+j,'<b>'+value+'</b><i style="--length:'+Math.max(3,100*value/maximum)+'%"></i>',x.stage===j?'chosen':'','Preset '+(j+1))).join('')+'</div></div>'
 }
 if(page===2&&h>=318){
  let list=parts.map((part,j)=>btn('part:'+j,'<span>'+part+'</span><b>'+esc(x.draft.bindings[j])+'</b>',x.button===j?'chosen':'')).join('')
  return '<div class="task-body"><div class="mapping">'+list+'</div>'+row(btn('bind','Set binding','solid')+btn('clear','Clear'))+'</div>'
 }
 if(page===3){
  let list=keys.slice(0,6).map(([label],j)=>btn('key:'+j,label,x.key===j?'chosen':'')).join('')
  return '<div class="task-body">'+row(list)+content+'</div>'
 }
 return content
}
function actions(x,w){
 if(page===3)return '<p>Local to this Mac</p>'+btn('permissions','Permissions')
 let dirty=changed(x)
 let save=!kb()&&x.saved[0]&&!dirty&&x.draft.enabled?btn('flash','Save to mouse…'):kb()&&x.live?btn('stop','Stop lighting'):''
 return (w>610?'<p>'+esc(x.status||(dirty?'Unapplied changes':device()))+'</p>':'')+save+btn('undo',icon('undo')+'Undo','','Undo changes',!dirty)+btn('apply',kb()?'Apply lighting':'Apply','solid')
}
function frame(st){
 let {id:i,aperture,scene,cols,rows,grid,tone,mode}=st,x=states[i-1]
 let C=cols.split(' ').map(Number),R=rows.split(' ').map(Number),areas=grid.split('/')
 let style='--ac:'+(aperture?tone:'#f7f7f8')+';--glow:'+(x.draft.enabled||kb()?x.draft.lights[zone(x)]:'transparent')+';grid-template-columns:'+C.join('px ')+'px;grid-template-rows:'+R.join('px ')+'px;grid-template-areas:'+areas.map(a=>"'"+a.split('').join(' ')+"'").join(' ')
 function block(key){
 let w=C.reduce((v,n,j)=>v+(areas.some(l=>l[j]===key)?n:0),0)
 let h=R.reduce((v,n,j)=>v+(areas[j].includes(key)?n:0),0)
 let content=''
 switch(key){
 case 'b':content=icon('mark')+(w>=120?'Rebind':'');break
 case 'd':content=devices(st,w,h);break
 case 'n':content=navigation(st,w,h);break
 case 'p':content=btn('profiles',icon('profile')+(w<120?'':'<span>'+esc(x.names[+kb()])+'</span>'+icon('down')),'','Profiles');break
 case 's':content=art(i,x);break
 case 'h':content='<h1>'+title()+'</h1>';break
 case 't':content=targets(x);break
 case 'e':content=editor(st,x,w,h);break
 case 'f':content=bank(x);break
 case 'a':content=actions(x,w);break
 }
 return '<section class="'+key+(w<120?' thin':'')+(h>135?' tall':'')+(w<340?' compact':'')+'" style="grid-area:'+key+'">'+content+'</section>'
 }
 let body=page===5?block('b')+'<div class="empty">'+icon('usb')+'<h1>No devices connected</h1><p>Connect a Sensei 310 or K95 RGB Platinum via USB.</p>'+btn('page:0','Scan for devices','solid')+'</div>':[...new Set(grid.replaceAll('/',''))].map(block).join('')
 return '<div class="frame '+(aperture?'ap':'fo')+' '+st.code+' '+scene+(kb()?' kb':'')+' screen'+page+'" style="'+style+'">'+body+'</div>'
}
function scale(){
 document.querySelectorAll('.wrap').forEach(w=>w.firstElementChild.style.transform='scale('+w.getBoundingClientRect().width/1200+')')
}
function render(){
 let st=studies[id-1]
 $('header').innerHTML=(id?btn('back',icon('grid')+'Gallery')+btn('prev',icon('back'),'','Previous')+btn('next',icon('next'),'','Next')+btn('pair','View '+studies[id>10?id-11:id+9].code):['All 20','Aperture','Focus'].map((v,j)=>btn('filter:'+j,v,!short&&j===filter?'active':'')).join('')+btn('short',icon('star')+'Shortlist · '+faves.length,short?'active':''))+'<div class="spacer"></div>'+select('page',pages,page)
 main.className=id?'detail':'overview'
 if(id)main.innerHTML='<div class="intro">'+star(id)+'<b>'+st.code+'　'+st.name+'</b><span>'+st.idea+'</span><small>Interactive preview</small></div>'+wrap(st)
 else{
 let list=visible()
 main.innerHTML='<div class="lead"><div><small>REBIND　 /　 ROUND 02</small><h1>'+(short?'Shortlist':filter===1?'Aperture':filter===2?'Focus':'Aperture  +  Focus')+'</h1></div><p>Open a design to try it. Use ← → to browse and Esc to return.<br>Switch screens above to compare layouts. All edits are simulated.</p></div><div class="gallery">'+list.map(s=>'<article><div role="button" tabindex="0" aria-label="Open '+s.code+'">'+wrap(s)+'</div><div class="caption">'+btn('open:'+s.id,'<em>'+s.code+'</em>'+s.name)+star(s.id)+'</div><p>'+s.idea+'</p></article>').join('')+'</div>'+(list.length?'':'<p>Star a design to compare it here.</p>')
 main.querySelectorAll('[role=button]').forEach((el,j)=>{el.dataset.do='open:'+list[j].id;el.firstElementChild.inert=true})
 }
 main.querySelectorAll('canvas').forEach(paint)
 scale()
}
function openDesign(n){
 if(!id)overviewY=scrollY
 id=n;history.replaceState(null,'','#'+id+'-'+page);render();scrollTo(0,id?0:overviewY)
}
window.onresize=scale
let [start,scene]=location.hash.slice(1).split('-').map(Number)
if(pages[scene])page=scene
if(studies[start-1])id=start
render()
