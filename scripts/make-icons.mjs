// Regenerates the site's icon files from public/logo.png (pixel art, so scaled with nearest-neighbour):
//   node scripts/make-icons.mjs
import sharp from "sharp";
import fs from "node:fs";

const src = "public/logo.png";
const bg = { r: 255, g: 255, b: 235, alpha: 1 }; // #FFFFEB
const nn = { kernel: "nearest" };

const plain = (size) => sharp(src).resize(size, size, nn).png({ compressionLevel: 9 });
const padded = async (size, inner) => {
  const logo = await sharp(src).resize(inner, inner, nn).png().toBuffer();
  return sharp({ create: { width: size, height: size, channels: 4, background: bg } })
    .composite([{ input: logo, gravity: "center" }])
    .png({ compressionLevel: 9 });
};

await plain(16).toFile("public/favicon-16x16.png");
await plain(32).toFile("public/favicon-32x32.png");
await (await padded(180, 144)).toFile("public/apple-touch-icon.png"); // 180 x 180, iOS rounds the corners itself
await (await padded(192, 160)).toFile("public/icon-192.png");
await (await padded(512, 420)).toFile("public/icon-512.png");
fs.copyFileSync("public/favicon-32x32.png", "public/favicon.png");
console.log("icons written");
