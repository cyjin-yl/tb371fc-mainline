# SPDX-License-Identifier: GPL-2.0-only
from htalib import *
print(len(NAMES)); print(' '.join('%d:%s'%(i,n) for i,n in enumerate(NAMES) if n in('INPUT','OUTPUT','Nop','Const') or n.endswith(('to8','_8')) and not n.endswith('ref')))
