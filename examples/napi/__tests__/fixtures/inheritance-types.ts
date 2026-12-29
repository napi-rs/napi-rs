// Type-checked by inheritance-types.spec.ts. Every `@ts-expect-error` must
// fire, so the declarations stay instance-only.
import {
  InheritanceBase,
  InheritanceChild,
  InheritanceCopyBase,
  InheritanceCopyChild,
  InheritanceGrandchild,
  InheritanceOverride,
  InheritanceReadonlyBase,
  InheritanceReadonlyChild,
  InheritanceSibling,
  inheritanceExactArgument,
} from '../../index.cjs'

const child = InheritanceChild.create(1, 2)
const grandchild = InheritanceGrandchild.create(1, 2, 3)

// Inherited instance members.
export const value: number = child.value + child.amount + child.doubled()
child.increment()
child.amount = 4
export const own: number =
  grandchild.ownValue() + grandchild.doubled() + grandchild.leaf

// A `Reference` to another class does not make a method exact-only.
export const withOther: number = child.addOther(new InheritanceCopyBase(1))

// An exact-only setter leaves the property readable on a child.
new InheritanceReadonlyBase(1).amount = 2
const readonlyChild = InheritanceReadonlyChild.create(1)
export const readable: number = readonlyChild.amount
// @ts-expect-error the setter takes its own class's `Reference`, so it is exact-only.
readonlyChild.amount = 2

// A child is assignable to its parent's instance type, minus exact-only members.
export const asChild: InheritanceChild = grandchild
export const asBase: Omit<InheritanceBase, 'exactValue' | 'thisValue'> = child

// A child's own members replace inherited ones, whatever their types.
const override = InheritanceOverride.create(1, 2, 'a')
export const overridden: string =
  override.value + override.doubled('-') + override.ownValue()
export const kept: number = override.amount + override.extra
// @ts-expect-error the root's `doubled()` signature is replaced, not overloaded.
override.doubled()

// @ts-expect-error methods taking their own class's `Reference` are exact-only.
child.exactValue()
// @ts-expect-error typed `This<&Parent>` methods are exact-only.
child.thisValue()
// @ts-expect-error a child is not a full `InheritanceBase` (exactValue is missing).
export const notBase: InheritanceBase = child
// @ts-expect-error rejected only because `child` lacks those exact-only members.
inheritanceExactArgument(child)

// Known v1 gap: `InheritanceCopyBase` has no exact-only members, so a child is
// assignable to it and these type-check. By-value and `&Parent` parameters still
// throw for a child at runtime, as inheritance.spec.ts asserts.
const copyChild = InheritanceCopyChild.create(1, 2)
export const asCopyBase: InheritanceCopyBase = copyChild
new InheritanceCopyBase(1).addAssign(copyChild)

// @ts-expect-error statics and factories are not inherited.
InheritanceChild.fromValue(1)
// @ts-expect-error a child class has no constructor.
new InheritanceChild(1)
// @ts-expect-error siblings are unrelated.
export const notSibling: InheritanceChild = InheritanceSibling.create(1)
