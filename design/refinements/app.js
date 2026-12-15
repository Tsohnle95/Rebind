const $=s=>document.querySelector(s), main=$('main'), modal=$('dialog')
const pages=['Mouse lighting','Mouse DPI','Mouse buttons','Key bindings','Keyboard lighting','Disconnected']
const paths={
 mouse:'M5 10a7 7 0 0 1 14 0v5a7 7 0 0 1-14 0z M12 3v6',
 keyboard:'M2 5h20v14H2z M5 9h1m3 0h1m3 0h1m3 0h1M5 12h1m3 0h1m3 0h1m3 0h1M8 15h8',
 light:'M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5M7 12a5 5 0 1 0 10 0a5 5 0 1 0-10 0',
 dpi:'M3 18a10 10 0 1 1 18 0M12 15l5-6M10 16a2 2 0 1 0 4 0a2 2 0 1 0-4 0',
 click:'M4 3l6 17 2-7 7-3zM14 14l6 6', profile:'M3 5h7l2 3h9v11H3z',
 mark:'M3 19L11 5h5L8 19zm10 0 6-10 2 4-3.5 6z',
 grid:'M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z',
 star:'M12 2l3 6.5 7 1-5 5 1.2 7-6.2-3.4-6.2 3.4 1.2-7-5-5 7-1z',
 back:'M15 5l-7 7 7 7',next:'M9 5l7 7-7 7',down:'M6 9l6 6 6-6',
 undo:'M3 10h11a6 6 0 0 1 0 12h-2M8 5l-5 5 5 5',plus:'M12 4v16M4 12h16',
 usb:'M9 3v5m6-5v5M6 8h12v4a6 6 0 0 1-12 0zM12 18v4'
}
const icon=k=>'<svg viewBox="0 0 24 24" aria-hidden="true"><path d="'+paths[k]+'"/></svg>'
const esc=s=>String(s).replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('"','&quot;')
const btn=(cmd,label,cls='',title='',off=false)=>'<button data-do="'+esc(cmd)+'" class="'+cls+'" '+(title?'title="'+esc(title)+'" aria-label="'+esc(title)+'"':'')+(off?' disabled':'')+'>'+label+'</button>'
const num=n=>String(n).padStart(2,'0'), row=x=>'<div class="row">'+x+'</div>'
const keyboardImage="../../crates/configurator/ui/keyboard/corsair-k95-top.png",mouseImage="../../crates/configurator/ui/mouse/body.png"
// Inline alpha masks because browsers restrict CSS masks on file URLs.
const masks={"logo": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAPoAAAFKCAYAAAA0UUL8AAADrElEQVR4nO3bz8tmYxgH8Os2ZibKj0TJhsUUycJKEhs1s1dWskTKQlkgzX9AKRtJ/gBhNQtJlKT8A2PBzm8hxuj1Y8b71T2uM515smCh93nH51Nv9/Pe1zmn5+npuu7rnPOcKgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA/p/GXr8B/htJ5nd7yXy5zI0xdjs258cqljHGuddJDixz632A/VcA/nWM/c0Xe5FZJesVVfV8VV1VVWer6lBVPTXG+CTJnVX1dFXtVNVlVfVZx35J8nhV3VtVp6rq2qp6Y4zxyuwCrO6wJZJc2uOL+ctOjy8nOZTkmiQf9dyvPT7Y+xzt/3/v8askR2bxsNrDlljOr5Pc14n6dZKfk3yQ5PKOvdSxT5OcSfJcz1+X5OPe/ssej63O6YG9NpOxV94bknzRifpdj3f1Nvd3kn+TZLbpHya5umOzPU/vOz27cXEO2KKW/bVO1LkqT8d7/qaeO90FYI53d+yBVau+0wXgyqV47PVnAy5s2R9dteyzLX8nyeEZT3Iiye6qADzZ+xzpBD/VBeCnJHd0TMsO22BJxiQ3J/lx9fd9kls79thqlZ8F4K0uAAeTvNkFYGnZn+l9tOywDfqc/EAn7LtJzvZqPj3U29y+Sv4fNgrAE39TAOaxtOywhS378Y0Laa/2/Lyd9l6S31Yt+8Mdu60T/9vVeEvHtOywZUl+LBf6vK+8z1X5hZ6biT69vrqVttxLn13A9Mj6uFxcXFHdx237/H36bM2r6saq+qOq5r3yk2OMk30V/mhVHayqM1V1uKreH2PM1v36qrqnfxk350+PMd5ejrnXnw34B9wSY5MVfZ9bPYl2fmr1lNpmG77bXcDyZNt5Y4zZEQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAECd8ydtGeOYjqI4zAAAAABJRU5ErkJggg==", "wheel": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAPoAAAFKCAYAAAA0UUL8AAAEXElEQVR4nO3d32odVRQH4D2NrWmVSpRaH0K8UPpO+j59Ny8qQqG3xba2kjQmS0b2hkXoRc+eFOcsvw/CgeHMOoE9v+w/Z/akNQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAP7fImLZQw3gE4mIO7dYS9hhb0YwI+JhRJxuqHM/Is5yTWBHPXlE/BwRv0fET/n4gTV+jIjnEfHLoTWAT9+TP+4hv4qIJ/3YyUTQn0TEZUT8ttbMn8Hx8te6Thv+0Fr7rrV22Vr7rB+LiXonvca3rbXvb3wGR2pcENSwhjT34of0xPm99/qrgBehIeuI3p7rz8xQe/T+S/9Z/2Bc3/LvyH9E0GsZIb07ee7qNF0XM0N/dkjQaxnD9nWOPRvU8xR8QS9C0Gu15Qjm5/11Zgh/mup99Ko9+ybodUTqhd9vqPPXjWkABQh6HZHCPlbNZ3zZX9eFOEP3IgS9jhHy1bsNdf78wFSAIyfodeRgfrWhztf99crQvQ5Br+MkzdFf9WMzPfLLdDOVOXoRgl7H331evYbzi35sJqhjNDBqUYCg1+vR18C/3dCjv+vDdgoR9DqW1BOP78KXyVtg16C7NgrRmPWG7rNfiy1pbj6G7W6YKULQ61h6e66Bv+jHDgn8eO/bXuPQ89kxQa83R3/QWnu4YZvq2eTQnx0T9JreTJwzeu/1qznbU4sR9DquUi/8zcT5uUffcgstOyTodUR63XILbN4Q4/ooQkPWkVfItyyijYW4lSF8EYJes03vbzh/LOStrLoXIeh1jN433+veJu91z/N9ChD0ekP3ZePutbNUy9C9CEGv53xy99p47+u0IOdx4EUIeh2Rwjmze+1DT4HVoxch6HVcp8Ceb+jRL1KtvALPERP0OpbUpjO3sI733k1DdotxRQh6zRtmtmxqGfNzX60VYrGllus+3J5p19F737ux5ZUCBL2W9/3215nnuo8e/LyvvI9/AkEBgl5H9JBepN55Zo59nWp4pFQR5uh1jGDm3jwmg37Zz/WEmSIE/fiNefSvrbU/+oMnxj9ZnL0mHvQ97c9ufAZHStCP3LIsERF3lmV50Vp72sO+Zch92efoT5dled5rW4GHPYiIf+fjEfEoIqZ3r0XEaUQ8zjWBHbnNYAo57NhtBFTIAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACgfYR/AO8KEGfuBnBxAAAAAElFTkSuQmCC"}
const parts=['Left click','Right click','Middle click','Left front','Left rear','Right front','Right rear']
const colors=['#ff6256','#ffac51','#f9db69','#79e8ab','#49c8f9','#657bff','#c597ff','#f981c6']
const defaults={lights:['#77efbb','#b19bff','#67c9ff'],enabled:true,dpi:[800,1600,3200],bindings:['Left click','Right click','Middle click','Back','Forward','Disabled','Disabled']}
const clone=x=>JSON.parse(JSON.stringify(x))
function initial(i){
 let draft=clone(defaults)
 draft.lights= [studies[i-1].tone, '#b6a5ff','#65cfff']
 return {draft,applied:clone(draft),saved:[false,false],zone:0,stage:0,button:3,key:0,maps:{0:'⌘ + Shift + 4'},swatches:[colors.slice(0,6),colors.slice(2),colors.slice(1,7)],names:['Daily','Daily'],profiles:[{Daily:clone(draft),Studio:{...clone(draft),lights:['#ff7952','#ffaa35','#ff9955'],dpi:[400,1200]}},{Daily:clone(draft),Studio:{...clone(draft),lights:['#ff7952','#ffaa35','#ff9955']}}],status:'',output:false,live:false}
}
const states=studies.map(x=>initial(x.id))
let overviewY=0,id=0,page=0,short=false,faves=[],capture=false
try{faves=JSON.parse(localStorage.refinedPicks||'[]')}catch{}
const kb=()=>page===3||page===4, light=()=>page===0||page===4
const zone=x=>kb()?2:x.zone
const select=(cmd,items,current)=>'<select aria-label="'+cmd+'" data-change="'+cmd+'">'+items.map((v,i)=>'<option value="'+i+'" '+(i===current?'selected':'')+'>'+esc(v)+'</option>').join('')+'</select>'
function art(i,x){
 let d=x.draft
 if(kb())return '<div class="board"><img alt="Corsair K95 RGB Platinum" src="'+keyboardImage+'">'+(page===3?keys.map(([label,a,b,w,h],j)=>'<button title="'+esc(keyName(j))+'" data-do="key:'+j+'" class="'+(x.key===j?'hit':'')+'" style="left:'+a/7.4+'%;top:'+b/3+'%;width:'+w/7.4+'%;height:'+h/3+'%"></button>').join(''):'')+'</div>'
 let points=page===2?[[38,25],[62,25],[50,29],[23,45],[22,57],[77,45],[78,57]]:page===0?[[50,78],[50,27]]:[]
 return '<div class="mouse"><img alt="Sensei 310" src="'+mouseImage+'">'+['logo','wheel'].map((l,j)=>'<i style="background:'+(d.enabled?d.lights[j]:'#111')+';mask-image:url('+masks[l]+')"></i>').join('')+points.map(([a,b],j)=>'<button style="left:'+a+'%;top:'+b+'%" title="'+(page===2?parts[j]:j?'Wheel':'Logo')+'" class="'+((page===2?x.button:x.zone)===j?'hit':'')+'" data-do="part:'+j+'">'+(page===2?j+1:'')+'</button>').join('')+'</div>'
}
function keyName(j){return (keys[j][1]>=599?'Num ':'')+keys[j][0]}
function edit(x,m){
 if(light())return mixer(x,m)
 if(page===1){
 let v=x.draft.dpi[x.stage]
 return '<div class="stack"><div class="figure"><input aria-label="Sensitivity" style="--digits:'+String(v).length+'" type="number" min="100" max="12000" step="100" value="'+v+'"> DPI</div><input aria-label="DPI" type="range" min="100" max="12000" step="100" value="'+v+'">'+row('<small>100</small><small>12,000</small>')+'<p>'+(x.stage<2?'The mouse CPI button cycles presets 1 and 2.':'This preset is available in Rebind only.')+'</p></div>'
 }
 let mouse=page===2,g=x.key<6&&!mouse, value=mouse?x.draft.bindings[x.button]:x.maps[x.key]||'Unbound'
 return '<div class="stack"><small>'+(mouse?'Mouse button':g?'G-key action':'macOS mapping')+'</small><strong class="binding">'+esc(value)+'</strong>'+row(btn('bind','Set binding','solid')+btn('clear','Clear'))+(g?row(btn('macro','Text macro')):'')+'</div>'
}
function bank(x){
 if(light()){
 let sw=x.swatches[zone(x)]
 return '<small>Saved colours</small><div class="swatches">'+sw.map((c,j)=>btn('swatch:'+j,'<i style="background:'+c+'"></i>','',c+' · Right-click to remove')).join('')+btn('add',icon('plus'),'','Save current colour',sw.length>=10)+'</div>'
 }
 if(page===1)return '<small>Presets</small>'+row(btn('addDpi','Add','', '',x.draft.dpi.length===4)+btn('removeDpi','Remove last','','',x.draft.dpi.length===2))
 if(page===2)return '<small>Button map</small>'+row(btn('list','View all 7')+btn('reset','Defaults'))
 return '<small>G-key output</small>'+row(btn('output',x.output?'Disable':'Enable')+btn('list','Mappings'))
}
function changed(x){return JSON.stringify(subset(x.draft))!==JSON.stringify(subset(x.applied))}
function subset(d,profile=false){return kb()?{keyboard:d.lights[2]}:{colors:d.lights.slice(0,2),enabled:d.enabled,dpi:d.dpi,bindings:profile?undefined:d.bindings}}
function copyDevice(to,from,profile=false){
 if(kb())to.lights[2]=from.lights[2]
 else {let k=to.lights[2],b=to.bindings;Object.assign(to,clone(from));to.lights[2]=k;if(profile)to.bindings=b}
}
function popup(title,body){
 modal.className='popup'
 modal.style.cssText=$('.frame')?.style.cssText||'--bg:#202124;--ink:white;--paper:#252629;--ac:white;--on:black'
 modal.innerHTML=row('<h2>'+esc(title)+'</h2>'+btn('close','×','','Close'))+body
 modal.showModal()
}
function profileDialog(x){
 popup('Profiles',Object.keys(x.profiles[+kb()]).map((name,j)=>row(btn('load:'+j,esc(name),name===x.names[+kb()]?'chosen':'')+btn('delete:'+j,'Delete'))).join('')+'<p>Profiles store lighting'+(kb()?'':' and DPI')+' in this demo. Bindings stay separate.</p><input id="name" maxlength="24" aria-label="Profile name" placeholder="New profile name">'+row(btn('create','Save as new')+btn('save','Update current','solid')))
}
function act(cmd){
 let [op,arg]=cmd.split(':'),j=Number(arg),x=states[id-1],d=x?.draft,z=x&&zone(x),k=+kb(),profiles=x?.profiles[k],name=profiles&&Object.keys(profiles)[j]
 let field=modal.querySelector('input')?.value.trim()
 if(modal.open)modal.close()
 capture=false
 switch(op){
 case 'close':return
 case 'filter':filter=j;short=false;overviewY=0;scrollTo(0,0);return openDesign(0)
 case 'pair':filter=0;short=false;return openDesign(id>10?id-10:id+10)
 case 'back':return openDesign(0)
 case 'short':short=true;overviewY=0;scrollTo(0,0);return openDesign(0)
 case 'open':return openDesign(j)
 case 'prev':case 'next':{let ids=visible().map(s=>s.id);return openDesign(ids[(ids.indexOf(id)+(op==='next'?1:-1)+ids.length)%ids.length]||0)}
 case 'star':faves=faves.includes(j)?faves.filter(v=>v!==j):[...faves,j];try{localStorage.refinedPicks=JSON.stringify(faves)}catch{}break
 case 'page':page=j;states.forEach(s=>s.status='');return openDesign(id)
 case 'devices':return popup('Devices',btn('page:0','Sensei 310')+btn('page:3','K95 RGB Platinum'))
 case 'tasks':return popup('Switch task',pages.slice(0,5).map((p,i)=>btn('page:'+i,p)).join(''))
 case 'part':if(page===1)x.stage=j;else if(page===2)x.button=j;else if(!kb())x.zone=j;break
 case 'key':x.key=j;break
 case 'toggle':d.enabled=!d.enabled;break
 case 'swatch':d.lights[z]=x.swatches[z][j];break
 case 'drop':x.swatches[z].splice(j,1);break
 case 'add':if(x.swatches[z].length<10)x.swatches[z].push(d.lights[z]);break
 case 'tile':{let ctx=document.createElement('canvas').getContext('2d');ctx.fillStyle='hsl('+j%12*30+' 85% '+[75,57,38][Math.floor(j/12)]+'%)';d.lights[z]=ctx.fillStyle;break}
 case 'addDpi':d.dpi.push(Math.min(12000,d.dpi.at(-1)+800));x.stage=d.dpi.length-1;break
 case 'removeDpi':d.dpi.pop();x.stage=Math.min(x.stage,d.dpi.length-1);break
 case 'reset':d.bindings=defaults.bindings.slice();break
 case 'list':return popup('Bindings',(page===2?parts.map((p,i)=>row(btn('part:'+i,p)+esc(d.bindings[i]))):Object.entries(x.maps).map(([i,m])=>row(btn('key:'+i,esc(keyName(i)))+esc(m)))).join('')||'<p>No mappings</p>')
 case 'bind':capture=true;return popup('Press a key','<p>Include modifiers for a shortcut. Esc cancels.</p>')
 case 'clear':if(page===2)d.bindings[x.button]=defaults.bindings[x.button];else delete x.maps[x.key];break
 case 'macro':return popup('Text macro · '+keyName(x.key),'<input placeholder="Text to type" maxlength="100">'+btn('text','Save macro','solid'))
 case 'text':if(field)x.maps[x.key]=field;break
 case 'output':if(x.output){x.output=false;break}return permissions()
 case 'permissions':return permissions()
 case 'enable':x.output=true;break
 case 'profiles':return profileDialog(x)
 case 'create':if(!field||field in profiles)return profileDialog(x);x.names[k]=field;profiles[field]=clone(d);break
 case 'save':profiles[x.names[k]]=clone(d);break
 case 'load':x.names[k]=name;copyDevice(d,profiles[name],true);x.stage=0;break
 case 'delete':if(Object.keys(profiles).length<2)return popup('Keep one profile','<p>Create another profile first.</p>');delete profiles[name];if(x.names[k]===name){x.names[k]=Object.keys(profiles)[0];copyDevice(d,profiles[x.names[k]],true);x.stage=0};return renderAndProfiles(x)
 case 'apply':copyDevice(x.applied,d);x.saved[k]=true;if(k)x.live=true;x.status='Applied in preview';break
 case 'stop':x.live=false;x.status='Onboard lighting restored';break
 case 'undo':copyDevice(d,x.applied);x.stage=0;break
 case 'flash':return popup('Save to mouse flash?','<p>On the device, this would permanently write applied settings. They cannot be read back or undone.</p>'+row(btn('close','Cancel')+btn('confirm','Simulate save','solid')))
 case 'confirm':x.status='Simulated save';break
 }
 if(x&&!['apply','stop','confirm','star'].includes(op))x.status=''
 render()
 if(['apply','confirm','create','save','stop'].includes(op))toast(x.status||'Profile saved in demo')
}
function renderAndProfiles(x){render();profileDialog(x)}
function permissions(){popup('G-key output','<p>Input Monitoring reads G-key presses. Accessibility sends the assigned keys. Both are required on macOS.</p>'+btn('enable','Simulate both grants','solid'))}
function toast(s){let el=document.createElement('aside');el.textContent=s;document.body.append(el);setTimeout(()=>el.remove(),1700)}
document.onclick=e=>{
 let b=e.target.closest('[data-do]')
 if(b)return act(b.dataset.do)
 if(e.target.tagName==='CANVAS'){
 let a=e.target,r=a.getBoundingClientRect(),v=a.getContext('2d').getImageData((e.clientX-r.left)*a.width/r.width,(e.clientY-r.top)*a.height/r.height,1,1).data
 if(v[3])setLight(hex([...v].slice(0,3)))
 }
}
document.oncontextmenu=e=>{let b=e.target.closest('[data-do^="swatch:"]');if(id&&b){e.preventDefault();act(b.dataset.do.replace('swatch','drop'))}}
const hex=values=>'#'+values.map(v=>Number(v).toString(16).padStart(2,'0')).join('')
function setLight(c){let x=states[id-1];x.draft.lights[zone(x)]=c;x.status='';render()}
document.oninput=e=>{
 let a=e.target,x=states[id-1]
 if(!id||a.type!=='range')return
 if(page===1){
  x.draft.dpi[x.stage]=+a.value;$('input[type=number]').value=a.value;$('input[type=number]').style.setProperty('--digits',a.value.length)
  document.querySelectorAll('.preset-chart button').forEach((b,j)=>{
   b.firstElementChild.textContent=x.draft.dpi[j]
   b.lastElementChild.style.setProperty('--length',Math.max(3,100*x.draft.dpi[j]/Math.max(...x.draft.dpi))+'%')
  })
 }
 else{
 let c=hex([...main.querySelectorAll('[data-rgb]')].map(a=>a.value))
 x.draft.lights[zone(x)]=c;a.nextElementSibling.value=a.value;$('.hex').value=c;$('input[type=color]').value=c;$('.frame').style.setProperty('--glow',c)
 if(kb())$('.t .dot').style.background=c;else{$('.mouse').querySelectorAll('i')[x.zone].style.background=x.draft.enabled?c:'#111';$('.t .chosen i').style.background=c}
 }
}
document.onchange=e=>{
 let a=e.target
 if(a.dataset.change)return act(a.dataset.change+':'+a.value)
 if(!id||modal.open)return
 if(a.type==='number')states[id-1].draft.dpi[states[id-1].stage]=Math.min(12000,Math.max(100,Math.round(+a.value/100)*100))
 if(a.type==='color'||a.className==='hex'){let c=a.value.replace('#','');if(/^[a-f0-9]{6}$/i.test(c))return setLight('#'+c)}
 states[id-1].status='';render()
}
document.onkeydown=e=>{
 if(modal.open&&capture&&e.key!=='Escape'){
 e.preventDefault();if(['Meta','Control','Alt','Shift'].includes(e.key))return
 let v=[e.metaKey&&'⌘',e.ctrlKey&&'Ctrl',e.altKey&&'Option',e.shiftKey&&'Shift',e.key===' '?'Space':e.key.toUpperCase()].filter(Boolean).join(' + '),x=states[id-1]
 if(page===2)x.draft.bindings[x.button]=v;else x.maps[x.key]=v
 modal.close();capture=false;render();return
 }
 if(modal.open||e.target.matches('input,select'))return
 if(e.key==='Enter'&&e.target.matches('[role=button]'))return act(e.target.dataset.do)
 if(id&&short&&e.key==='Escape')return openDesign(0)
 if(id&&['ArrowLeft','ArrowRight','Escape'].includes(e.key))act(e.key==='Escape'?'open:0':e.key==='ArrowLeft'?'prev':'next')
}
