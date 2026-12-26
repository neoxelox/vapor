// Draws the faces of the macOS menu bar mark: the flat mark, and the mark
// with a round state sign set into its lower right corner. The curve is the
// one in marks/vapor-mark-orange.svg, at one place in every face, so the mark
// sits on the same pixels whatever the state.
//
// The glyph of a sign is an icon of the Phosphor set, read from
// icons/phosphor/, where its licence is. The tool scales the shape of the
// file and cuts it out of the sign. One sign has a heavier line than its
// icon, because the line is too thin to read at this size.
//
// A clear band keeps the sign apart from the mark. A light band looks wider
// than a dark one of the same width, so each face with a sign has two forms:
// one for a dark menu bar, and one for a light menu bar.
//
// `node menubar.cjs` writes each face to macos/menubar/ as a template SVG and
// as template PNGs at 1x and 2x. `node menubar.cjs <directory>` writes them
// there. Needs Node and rsvg-convert (librsvg), and not sharp.
const fs=require('fs'),path=require('path'),zlib=require('zlib'),{execFileSync}=require('child_process');
const root=path.resolve(__dirname,'..','..');
const W=22,H=18,PLACE='translate(1 3.3) scale(0.0775)';
const n=v=>Number(v.toFixed(5));
const markPath=()=>fs.readFileSync(path.join(root,'marks/vapor-mark-orange.svg'),'utf8').match(/ d="([^"]+)"/)[1];

// The sign is a solid circle with the glyph of the state cut out of it. It
// cuts the clear band out of the mark around itself. Its centre is on the
// half-point grid, so an upright line through it is sharp at 1x and 2x.
const SIGN={cx:17.5,cy:13.5,radius:4.5};
// The width of the clear band, by the end of the name of the file.
const BANDS={Dark:1.4,Light:1.05};

// The part of the file name of each face, and the glyph of its sign. The
// first face is the mark alone: with all in sync the menu bar shows no sign.
//
// `size` is the width in points of the 256 units of an icon, which has its
// middle on the middle of the sign. `line` draws the one line of the icon in
// units of it, with round ends, in place of its shape: the circle of that
// icon is the sign itself.
const FACES={
 '':null,
 // A sync is the circle with no glyph.
 Syncing:{},
 NotRunning:{icon:'pause-fill',size:5.8},
 NeedsYou:{icon:'hand-palm-fill',size:6.9},
 // Vapor cannot go on: an error, and a cloud that is out of reach. The
 // circle of the icon is 208 units wide, and its line 16. Here it has 28.
 Blocked:{icon:'prohibit-inset-fill',size:2*SIGN.radius*256/208,line:{from:93,to:163,width:28}},
};

function glyphBody({icon,size,line}){
 if(!icon)return '';
 const file=path.join(root,'icons/phosphor',`${icon}.svg`),shapes=[...fs.readFileSync(file,'utf8').matchAll(/<path d="([^"]+)"\/>/g)];
 if(shapes.length!==1)throw new Error(`${file} has ${shapes.length} shapes, and one is expected`);
 const shape=line?`<path d="M${line.from} ${line.from}L${line.to} ${line.to}" fill="none" stroke="#000" stroke-width="${line.width}" stroke-linecap="round"/>`:`<path d="${shapes[0][1]}" fill="#000"/>`;
 return `<g transform="scale(${n(size/256)}) translate(-128 -128)">${shape}</g>`;
}

function faceBody(part,band){
 const mark=`<path fill="#000" transform="${PLACE}" d="${markPath()}"/>`,glyph=FACES[part];
 if(!glyph)return mark;
 const {cx,cy,radius}=SIGN,box=`maskUnits="userSpaceOnUse" x="0" y="0" width="${W}" height="${H}"`;
 return `<defs><mask id="bite" ${box}><rect width="${W}" height="${H}" fill="#fff"/><circle cx="${cx}" cy="${cy}" r="${n(radius+band)}" fill="#000"/></mask>`
  +`<mask id="sign" ${box}><circle cx="${cx}" cy="${cy}" r="${radius}" fill="#fff"/><g transform="translate(${cx} ${cy})">${glyphBody(glyph)}</g></mask></defs>`
  +`<g mask="url(#bite)">${mark}</g><rect width="${W}" height="${H}" fill="#000" mask="url(#sign)"/>`;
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

// Every file of the menu bar mark. AppKit takes an image for a template when
// its name ends in that word.
function documents(){
 return Object.fromEntries(Object.entries(FACES).flatMap(([part,glyph])=>
  glyph?Object.entries(BANDS).map(([bar,band])=>[`VaporMenuBar${part}${bar}Template`,svg(faceBody(part,band))])
   :[[`VaporMenuBar${part}Template`,svg(faceBody(part))]]));
}

module.exports={W,H,SIGN,BANDS,FACES,faceBody,svg,png};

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
