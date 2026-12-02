// vite の emptyOutDir が web/dist/.gitkeep を消すため、ビルド後に作り直す。
// .gitkeep は「npm run build 前でも release ビルドが通るように」dist ディレクトリを確保するためのもの。
import { writeFileSync } from "node:fs";

writeFileSync("dist/.gitkeep", "");
