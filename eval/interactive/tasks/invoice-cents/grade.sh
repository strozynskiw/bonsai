set -e
python3 -m unittest discover -s tests -t . -q
python3 -B check_hidden.py
