"""
Usage:
	python gamestate_splitter.py [inputPath] [outputPath]
"""

import os
import sys
from pathlib import Path

def main() -> None:
	here = Path(__file__).resolve().parent
	inPath = Path(sys.argv[1]) if len(sys.argv) > 1 else here / "indented_gamestate.txt"
	if len(sys.argv) > 2:
		outDirPath = Path(sys.argv[2])
	else:
		os.mkdir(here / "split_gamestates")
		outDirPath = here / "split_gamestates"

	if not outDirPath.is_dir():
		print("ERROR: Must be a folder, not a file")
		return

	tabs = 0
	with open(inPath, "r") as readFile:
		i = 0
		j = 1
		outPath = outDirPath / f"split_gamestate{j}.txt"
		while readLine := readFile.readline():
			# print(str(i) + ": " + str(readLine))
			if i == 10000:
				i = 0
				j += 1
				if j > 10000:
					outPath = Path(str(outPath)[:-9] + str(j) + ".txt")
				elif j > 1000:
					outPath = Path(str(outPath)[:-8] + str(j) + ".txt")
				elif j > 100:
					outPath = Path(str(outPath)[:-7] + str(j) + ".txt")
				elif j > 10:
					outPath = Path(str(outPath)[:-6] + str(j) + ".txt")
				else:
					outPath = Path(str(outPath)[:-5] + str(j) + ".txt")
			with open(outPath, "a") as writeFile:
				writeFile.write(readLine)
			i += 1

if __name__ == "__main__":
	main()
