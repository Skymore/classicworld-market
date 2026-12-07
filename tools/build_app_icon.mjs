// 一根蕉's icons from one drawing (no external artwork): the app icon (assets/app-icon.svg, .png and
// the Windows .ico), the site's favicon and brand mark (web/img), the PWA, apple-touch and
// notification badge icons (web/icons) and the overlay's title-bar mark (frontend/desktop/public).
// Large sizes show the banana's face; at 48 px and under it is left out (it blurs) and the outline
// is thicker. Run: PLAYWRIGHT_MODULE=… PLAYWRIGHT_CHANNEL=msedge node tools/build_app_icon.mjs
import {mkdir,writeFile} from 'node:fs/promises';
import {createRequire} from 'node:module';
import {fileURLToPath} from 'node:url';
import path from 'node:path';
const {chromium}=createRequire(import.meta.url)(process.env.PLAYWRIGHT_MODULE || 'playwright');
const root=fileURLToPath(new URL('../',import.meta.url));
const BG='#222e3e';

/** The banana on a 256 box (stem top right, tip bottom left). */
function banana({face=true,stroke=10,mono=null}={}){
 const ink=mono||'#5b3a10',body=mono||'#ffd43b',shade=mono||'#f0a91d',stem=mono||'#7a5222';
 const eyes=face&&!mono?`
 <circle cx="118" cy="176" r="8.5" fill="#3a2410"/><circle cx="152" cy="158" r="8.5" fill="#3a2410"/>
 <circle cx="121" cy="173" r="2.8" fill="#fff"/><circle cx="155" cy="155" r="2.8" fill="#fff"/>
 <path d="M126 188 C 134 194 146 190 150 180" fill="none" stroke="#3a2410" stroke-width="5.5" stroke-linecap="round"/>
 <ellipse cx="102" cy="190" rx="10" ry="6" fill="#ff8f9f" opacity=".75"/><ellipse cx="168" cy="168" rx="10" ry="6" fill="#ff8f9f" opacity=".75"/>`:'';
 return `
 <path d="M184 56 C 216 104 210 196 116 214 C 84 220 52 210 42 194 C 36 184 44 174 58 176 C 118 182 164 140 166 70 C 166 58 176 50 184 56 Z" fill="${body}" stroke="${ink}" stroke-width="${stroke}" stroke-linejoin="round"/>
 ${mono?'':`<path d="M190 74 C 206 120 196 190 118 206 C 92 210 70 204 58 196 C 120 200 182 160 190 74 Z" fill="${shade}" opacity=".9"/>`}
 <path d="M172 58 L 178 32 C 180 25 192 26 192 34 L 190 60 Z" fill="${stem}" stroke="${ink}" stroke-width="${stroke-3}" stroke-linejoin="round"/>
 <path d="M44 190 C 40 184 44 178 52 178" fill="none" stroke="${ink}" stroke-width="${stroke}" stroke-linecap="round"/>${eyes}`;
}
const big=size=>size>48;
/** The app icon: the banana on the dark rounded square. */
function appIcon(size,{square=false,inset=1}={}){
 const art=banana(big(size)?{}:{face:false,stroke:16});
 const k=size/256*inset,o=(size-256*k)/2;
 const bg=square?`<rect width="${size}" height="${size}" fill="${BG}"/>`:`<rect width="${size}" height="${size}" rx="${size*.21}" fill="${BG}"/>`;
 return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${size} ${size}" width="${size}" height="${size}"><title>一根蕉</title>${bg}<g transform="translate(${o+2*k} ${o-6*k}) scale(${k})">${art}</g></svg>`;
}
/** The banana alone (favicon, brand mark next to the name, overlay title bar). */
const mark=opts=>`<svg xmlns="http://www.w3.org/2000/svg" viewBox="28 18 196 210"><title>一根蕉</title>${banana(opts)}</svg>`;

const files={
 'assets/app-icon.svg':appIcon(256),
 'web/img/favicon.svg':mark({face:false,stroke:16}),
 'web/img/brand.svg':mark({face:false,stroke:16}),
 'frontend/desktop/public/brand.svg':mark({face:false,stroke:16}),
};
for(const [name,svg] of Object.entries(files)){await mkdir(path.dirname(path.join(root,name)),{recursive:true});await writeFile(path.join(root,name),svg);}

const browser=await chromium.launch({channel:process.env.PLAYWRIGHT_CHANNEL || 'chrome',headless:true});
async function png(svg,size,transparent=true){
 const page=await browser.newPage({viewport:{width:size,height:size},deviceScaleFactor:1});
 await page.setContent(`<style>html,body{margin:0;background:transparent}svg{display:block}</style>${svg}`);
 const data=await page.screenshot({omitBackground:transparent});
 await page.close();
 return data;
}
const sizes=[16,24,32,48,64,128,256],frames=[];
try{
 for(const size of sizes)frames.push(await png(appIcon(size),size));
 await writeFile(path.join(root,'assets/app-icon.png'),await png(appIcon(512),512));
 await writeFile(path.join(root,'web/icons/icon-192.png'),await png(appIcon(192),192));
 await writeFile(path.join(root,'web/icons/icon-512.png'),await png(appIcon(512),512));
 // Maskable: full-bleed background, the banana inside the 80% safe zone.
 await writeFile(path.join(root,'web/icons/icon-maskable-512.png'),await png(appIcon(512,{square:true,inset:.78}),512,false));
 await writeFile(path.join(root,'web/icons/apple-touch-icon.png'),await png(appIcon(180,{square:true,inset:.9}),180,false));
 // Android status bar badge: a white silhouette on transparent.
 const badge=`<svg xmlns="http://www.w3.org/2000/svg" viewBox="28 18 196 210" width="96" height="96">${banana({face:false,stroke:14,mono:'#ffffff'})}</svg>`;
 await writeFile(path.join(root,'web/icons/badge-96.png'),await png(badge,96));
}finally{await browser.close();}
const header=Buffer.alloc(6+16*sizes.length);header.writeUInt16LE(1,2);header.writeUInt16LE(sizes.length,4);
let offset=header.length;
sizes.forEach((size,i)=>{const at=6+i*16;header[at]=header[at+1]=size===256?0:size;header.writeUInt16LE(1,at+4);header.writeUInt16LE(32,at+6);header.writeUInt32LE(frames[i].length,at+8);header.writeUInt32LE(offset,at+12);offset+=frames[i].length;});
await writeFile(path.join(root,'assets/app-icon.ico'),Buffer.concat([header,...frames]));
console.log(`Built 一根蕉 icons: app SVG/PNG/ICO (${sizes.join(', ')} px), favicon, brand mark, PWA, apple-touch and badge.`);
