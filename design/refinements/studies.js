// Each row describes the geometry of a 1200 × 760 desktop window.
// b brand, d devices, n tasks, p profile, s hardware, h heading,
// t target, e editor, f saved values, a actions.
const studies = [
 ['Precision','A fixed inspector with aligned colour values and a full device rail.','wheel','mint','rings',
 '216 584 400','80 80 80 336 104 80','bsh/dst/dse/nse/nsf/psa'],
 ['Slimline','Collapse the rail to icons and bring device selection above the preview.','field','ice','dots',
 '80 692 428','76 84 332 104 84 80','bdh/nst/nse/nse/nsf/psa'],
 ['Toolbox','Put the tools on the left and leave the right side clear for the hardware.','bars','mint','cross',
 '408 568 224','80 84 150 258 108 80','hsb/tsd/esd/esn/fsn/asp'],
 ['Bench','Keep the device tree in view and move the editor under the hardware.','strip','ice','rings',
 '212 284 412 292','76 152 204 248 80','bhhh/dsss/nsss/ntef/paaa'],
 ['Split rail','Separate device icons from task names and keep colours in a shelf below the preview.','wheel','mint','dots',
 '84 228 488 400','80 92 310 108 90 80','bpph/dnst/dnse/dnse/dnfe/dnfa'],
 ['Viewfinder','Select the active part on the canvas and use a compact floating inspector.','field','sky','cross',
 '200 572 428','80 104 288 104 104 80','bdp/nsh/nse/nst/nsf/nsa'],
 ['Palette','Keep saved colours at the left edge and switch tasks across the top.','samples','mint','rings',
 '208 584 408','76 84 132 276 112 80','bnp/dsh/dst/fse/fse/fsa'],
 ['Dock','Move task navigation into a bottom dock aligned with the action buttons.','bars','ice','dots',
 '216 568 416','80 84 332 104 80 80','bdp/ssh/sse/sst/ssf/nna'],
 ['Atlas','Keep the settings on the left and switch tasks just above the hardware.','strip','mint','cross',
 '420 480 300','76 84 84 332 104 80','bdp/hnn/tss/ess/fss/ass'],
 ['Quiet rail','Use a narrow tool strip and show the active device above the art.','ring','mint','rings',
 '96 692 412','80 80 344 100 76 80','bdp/nsh/nse/nst/nsf/naa'],

 ['Still','Group the controls on one axis and keep the device and profile in the header.','field','white','plain',
 '200 544 456','84 100 76 308 108 84','bdp/ssh/sst/sse/ssf/nna'],
 ['Headline','Switch tasks directly from the large title. The editor has no surrounding panel.','bars','white','mist',
 '212 492 496','84 112 76 300 104 84','bdp/nnt/sse/sse/ssf/ssa'],
 ['Left hand','Mirror the editor and give the device a full-height surface.','field','pearl','plain',
 '452 548 200','80 108 80 304 104 84','bdp/nss/tss/ess/fss/ass'],
 ['Low profile','Place the task switcher in the top line and run all editing tools along the bottom.','strip','white','mist',
 '208 316 376 300','80 336 262 82','bnnp/dsss/teef/aaaa'],
 ['Monochrome','Lead with the current value. Open the colour picker only when needed.','sample','white','plain',
 '200 536 464','84 84 306 96 106 84','bnp/ssd/sse/sst/ssf/hha'],
 ['Spotlight','Keep the device against a soft pool of light and the controls on a single sheet.','ring','pearl','mist',
 '192 536 472','84 84 76 326 106 84','bnp/ssh/sst/sse/ssf/dda'],
 ['Wide angle','Keep the active task and device on the left, with a long horizontal colour field.','field','white','plain',
 '204 460 536','80 108 84 296 108 84','bnp/ddh/sst/sse/ssf/ssa'],
 ['Floating desk','Use a compact picker next to the product and a single bottom toolbar.','wheel','white','mist',
 '204 532 464','84 112 366 118 80','bdp/sst/sse/ssf/nna'],
 ['Fine line','Use a slim top switcher, left-aligned controls and a single divider.','bars','pearl','plain',
 '456 536 208','80 84 76 332 104 84','bnp/hss/tss/ess/fss/add'],
 ['Cinema','Put the context below the device and use a borderless editor.','field','white','mist',
 '204 544 452','84 80 312 100 100 84','bnp/sst/sse/ssf/hhd/hha']
].map(([name,idea,mode,palette,scene,cols,rows,grid],index)=>{
 const id=index+1, aperture=id<=10
 const tone=({mint:'#83efbc',ice:'#9fe6e1',sky:'#9fcfff',white:'#f0eeff',pearl:'#c6cffc'})[palette]
 return {id,aperture,name,idea,mode,palette,scene,tone,cols,rows,grid,
  code:(aperture?'A':'F')+String(index%10+1).padStart(2,'0')}
})
