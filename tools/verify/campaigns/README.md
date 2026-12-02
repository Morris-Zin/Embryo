# Sale fingerprint fault detection campaign

Run from the repository root with the pinned Python development environment.

```sh
PYTHONPATH=tools python -B -m verify.campaigns.sale_fingerprint
PYTHONPATH=tools python -B -m verify.campaigns.sale_fingerprint --witnesses > sale-fingerprint-campaign.json
```

The campaign compares observed fingerprints with a finite partition of
semantically equal and distinct requests. It checks every pair within each
obligation by mapping both semantic classes to fingerprints and fingerprints
back to semantic classes. Reports include the attempted and observed input
counts for each obligation. With `--witnesses`, they include the first
distinguishing pair of each kind and the first execution error per obligation.
Execution errors give an incomplete campaign result. The command exits zero
when the application control passes and every currently registered
fingerprint canary produces a semantic counterexample.

## Independent evaluation

The existing law and frozen campaign `79acc53a7c734354c273376ec9904262d897f9ce`
each detected all five previously known fingerprint canaries. The campaign
observed 251 clean inputs across eight obligations and checked 8,861
within-obligation pair relationships.

A separate reviewer fixed the fault families and their distinguishing
witnesses before seeing the campaign. The SHA-256 of the sealed witness
source was `1488eb580ed43c32d283effdf6841ed0ba22a5f02540e87be1d46c883e110333`.
The ordinary law ran at edit tier with seed zero.

| Independently selected fault | Existing law | Frozen campaign |
| --- | --- | --- |
| Collapse adjacent identical rows | Detected | Detected |
| Convert an omitted override rate to zero when other rows specify a rate | Survived | Detected |
| Round authorized override rates to cents | Survived | Survived |
| Sort override prices independently of their item rows | Survived | Detected |

After unsealing, a regression retained the distinction between authorized
rates `10.123` and `10.124`. Submitted rates reach the fingerprint before the
invoice applies its configured rate precision, and invoice rate precision
can be three places. The expanded campaign detects the rounding fault and
covers 262 inputs across nine obligations. [Sale validation and posting](../../../apps/khitmee_ops/khitmee_ops/api/vouchers.py)

For recurring use, save the JSON together with the checkout and dependency
versions and compare results by obligation. Add each verified survivor to the
regression corpus. Measure generalization with a different set of independently
specified witnesses after freezing the next campaign revision. The 3/4 frozen
result measures sensitivity to these four fault families. The subsequent 4/4
replay measures retention. The experiment covers a bounded offline domain of
fingerprint inputs. It makes no claim about real transaction histories or
compatibility with persisted digests across changes in hash implementation.
