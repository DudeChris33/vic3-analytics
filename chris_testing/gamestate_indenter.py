"""
Usage:
	python gamestate_indenter.py [inputPath] [outputPath]
"""

import sys
from pathlib import Path

def main() -> None:
	here = Path(__file__).resolve().parent
	inPath = Path(sys.argv[1]) if len(sys.argv) > 1 else here / "gamestate.txt"
	outPath = Path(sys.argv[2]) if len(sys.argv) > 2 else here / "indented_gamestate.txt"

	tabs = 0
	with open(inPath, "r") as readFile:
		with open(outPath, "w") as writeFile:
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

				writeFile.write(writeLine)

if __name__ == "__main__":
	main()
