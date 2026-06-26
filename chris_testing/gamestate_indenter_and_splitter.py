"""
Usage:
	python gamestate_indenter_and_splitter.py [inputPath] [outputPath]
"""

import os
import sys
from pathlib import Path

def main() -> None:
	here = Path(__file__).resolve().parent
	inPath = Path(sys.argv[1]) if len(sys.argv) > 1 else here / "gamestate.txt"
	if len(sys.argv) > 2:
		outDirPath = Path(sys.argv[2])
	else:
		os.mkdir(here / "split_gamestates")
		outDirPath = here / "split_gamestates"

	if not outDirPath.is_dir():
		print("ERROR: Must be a folder, not a file")
		return

	tabs = 0
	j = 1
	with open(inPath, "r") as readFile:
		outPath = outDirPath / f"split_gamestate{j}.txt"
		while readLine := readFile.readline():
			openCount = readLine.count(r"{")
			closeCount = readLine.count(r"}")
			openIndex = readLine.find(r"{")
			closeIndex = readLine.find(r"}")
			if openCount == 0 and closeCount == 0:
				writeLine = tabs*"\t" + readLine.strip() + "\n"	# "case 1" + 
			elif openCount > closeCount:
				writeLine = tabs*"\t" + readLine.strip() + "\n"	# "case 2" + 
				tabs += openCount
				tabs -= closeCount
			elif openCount < closeCount:
				tabs += openCount
				tabs -= closeCount
				writeLine = tabs*"\t" + readLine.strip() + "\n"	# "case 3" + 
			elif openIndex != -1 and openIndex > closeIndex:
				tabs -= closeCount
				writeLine = tabs*"\t" + readLine.strip() + "\n"	# "case 4" + 
				tabs += openCount
			elif openIndex != -1 and openIndex < closeIndex:
				writeLine = tabs*"\t" + readLine.strip() + "\n"	# "case 5" + 
				tabs += openCount
				tabs -= closeCount
			else:
				writeLine = tabs*"\t" + readLine.strip() + "\n"	# "case 6" + 

			if tabs == 0:
				j += 1
				if j > 1000:
					outPath = Path(str(outPath)[:-8] + str(j) + ".txt")
				elif j > 100:
					outPath = Path(str(outPath)[:-7] + str(j) + ".txt")
				elif j > 10:
					outPath = Path(str(outPath)[:-6] + str(j) + ".txt")
				else:
					outPath = Path(str(outPath)[:-5] + str(j) + ".txt")
			with open(outPath, "a") as writeFile:
				writeFile.write(writeLine)

if __name__ == "__main__":
	main()
