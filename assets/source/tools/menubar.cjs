// Draws the faces of the macOS menu bar mark: the flat mark, and the mark
// with a round state sign set into its lower right corner. The curve is the
// one in marks/vapor-mark-orange.svg, at one place in every face, so the mark
// sits on the same pixels whatever the state.
//
// The glyph of a sign is an icon of the Lucide set, read from source/lucide/,
// where its licence is. No glyph is drawn here: the tool takes the shapes of
// the icon as the file has them, scales them, and cuts them out of the sign.
// The ring of a sync is a sign by itself, with no circle around it. The app
// turns it, so it is also a file of its own, and so is the mark behind it.
//
// `node menubar.cjs` writes each face to macos/menubar/ as a template SVG and
// as template PNGs at 1x and 2x. `node menubar.cjs <directory>` writes them
// there. Needs Node and rsvg-convert (librsvg), and not sharp.
const fs=require('fs'),path=require('path'),zlib=require('zlib'),{execFileSync}=require('child_process');
const root=path.resolve(__dirname,'..','..');
const W=22,H=18,PLACE='translate(1 3.3) scale(0.0775)';
const n=v=>Number(v.toFixed(3));
const markPath=()=>fs.readFileSync(path.join(root,'marks/vapor-mark-orange.svg'),'utf8').match(/ d="([^"]+)"/)[1];

// The sign is a solid circle with the glyph of the state cut out of it. It
// cuts a clear band of `gap` out of the mark around itself. Its centre is on
// the half-point grid, so an upright line through it is sharp at 1x and 2x.
const SIGN={cx:17.5,cy:13.5,radius:4.5,gap:1.4};
// The side of the picture that holds the ring alone, with the centre of the
// ring in its middle. It is a whole number of points, and so is its place on
// the face, which `MenuBarRing` in the app has too.
const RING=9;

// The file name of each face, and the glyph of its sign. The first face is
// the mark alone: with all in sync the menu bar shows no sign.
//
// A glyph is the `take` elements of a Lucide icon, with the centre of the
// icon on the centre of the sign. `leave` names the elements of the icon
// that the glyph does not have. `scale` is the size in points of one unit
// of the icon, which is 24 units wide. `line` is the width of its line in
// points: Lucide draws 2 units, which is too thin to read at this size.
// `fill` cuts out the inside of each shape and no line. `open` draws the
// glyph as the sign, with no circle to cut it out of.
const FACES={
 VaporMenuBarTemplate:null,
 // The open ring, as wide as the circle of the other signs but for half a
 // point on each side. Its opening is wider than its line.
 VaporMenuBarSyncingTemplate:{icon:'loader-circle',take:'path',scale:0.367,line:1.5,open:true},
 // The two bars, solid: the outline of a bar closes up at this size.
 VaporMenuBarNotRunningTemplate:{icon:'pause',take:'rect',scale:0.286,fill:true},
 // The exclamation mark without its circle: the sign is the circle. The
 // mark has less line than the arrows, so its line is heavier to look as
 // heavy. The scale makes the mark as tall as the two bars, which keeps
 // the dot apart from the line.
 VaporMenuBarNeedsYouTemplate:{icon:'circle-exclamation-point',take:'line',leave:['circle'],scale:0.5,line:1.25},
};

// The parts of a face whose sign moves, by the name of their files.
const PARTS={mark:'VaporMenuBarSyncingMarkTemplate',ring:'VaporMenuBarRingTemplate'};

// An icon that holds an element that its face neither takes nor leaves out
// stops the tool: after an update of the set, a glyph loses no part without
// a word.
function glyphBody({icon,take,leave=[],scale,line=0,fill=false},paint){
 const file=path.join(root,'source/lucide',`${icon}.svg`),source=fs.readFileSync(file,'utf8');
 const shapes=source.match(new RegExp(`<${take} [^>]*/>`,'g'));
 if(!shapes)throw new Error(`${file} has no <${take}> element`);
 const other=[...source.matchAll(/<([a-zA-Z]+)/g)].map(found=>found[1]).find(tag=>tag!=='svg'&&tag!==take&&!leave.includes(tag));
 if(other)throw new Error(`${file} holds a <${other}> element, which its face neither takes nor leaves out`);
 const colour=fill?`fill="${paint}" stroke="none"`:`fill="none" stroke="${paint}" stroke-width="${n(line/scale)}" stroke-linecap="round" stroke-linejoin="round"`;
 return `<g transform="scale(${scale}) translate(-12 -12)" ${colour}>${shapes.join('')}</g>`;
}

// `id` keeps the mask names apart when one document holds several faces.
// `sign` and `glyph` draw another form of a face, for a sheet that compares
// forms.
function faceBody(name,paint='#000',id=name,{sign=SIGN,glyph=FACES[name]}={}){
 const mark=`<path fill="${paint}" transform="${PLACE}" d="${markPath()}"/>`;
 if(!glyph)return mark;
 const {cx,cy,radius,gap}=sign,box=`maskUnits="userSpaceOnUse" x="0" y="0" width="${W}" height="${H}"`;
 return `<defs><mask id="${id}-bite" ${box}><rect width="${W}" height="${H}" fill="#fff"/><circle cx="${cx}" cy="${cy}" r="${n(radius+gap)}" fill="#000"/></mask>`
  +(glyph.open?'</defs>':`<mask id="${id}-sign" ${box}><circle cx="${cx}" cy="${cy}" r="${radius}" fill="#fff"/><g transform="translate(${cx} ${cy})">${glyphBody(glyph,'#000')}</g></mask></defs>`)
  +`<g mask="url(#${id}-bite)">${mark}</g>`
  +(glyph.bare?'':glyph.open?`<g transform="translate(${cx} ${cy})">${glyphBody(glyph,paint)}</g>`:`<rect width="${W}" height="${H}" fill="${paint}" mask="url(#${id}-sign)"/>`);
}
const svg=(body,width=W,height=H)=>`<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}">${body}</svg>\n`;

// AppKit reads the density to size an image in points: 72 dpi at 1x, 144 at 2x.
function png(document,scale){
 const out=execFileSync('rsvg-convert',['-z',String(scale),'-f','png'],{input:document});
 const data=Buffer.alloc(9),perMetre=Math.round(72*scale/0.0254);data.writeUInt32BE(perMetre,0);data.writeUInt32BE(perMetre,4);data[8]=1;
 const type=Buffer.from('pHYs'),chunk=Buffer.alloc(21);chunk.writeUInt32BE(9,0);type.copy(chunk,4);data.copy(chunk,8);chunk.writeUInt32BE(zlib.crc32(Buffer.concat([type,data])),17);
 const afterHeader=8+12+out.readUInt32BE(8);
 return Buffer.concat([out.subarray(0,afterHeader),chunk,out.subarray(afterHeader)]);
}

// Every file of the menu bar mark: the faces, and the two parts of the one
// that moves.
function documents(){
 const syncing=FACES.VaporMenuBarSyncingTemplate;
 return {
  ...Object.fromEntries(Object.keys(FACES).map(name=>[name,svg(faceBody(name))])),
  [PARTS.mark]:svg(faceBody(PARTS.mark,'#000',PARTS.mark,{glyph:{...syncing,bare:true}})),
  [PARTS.ring]:svg(`<g transform="translate(${RING/2} ${RING/2})">${glyphBody(syncing,'#000')}</g>`,RING,RING),
 };
}

module.exports={W,H,SIGN,FACES,faceBody,svg,png};

if(require.main===module){
 const dir=process.argv[2]||path.join(root,'macos/menubar');
 fs.mkdirSync(dir,{recursive:true});
 const all=documents();
 for(const [name,document] of Object.entries(all)){
  fs.writeFileSync(path.join(dir,`${name}.svg`),document);
  fs.writeFileSync(path.join(dir,`${name}.png`),png(document,1));
  fs.writeFileSync(path.join(dir,`${name}@2x.png`),png(document,2));
 }
 console.log(`Wrote ${Object.keys(all).length} files to ${dir}`);
}
