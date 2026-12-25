from .coupons import CouponExpired, discount


class Checkout:
    def __init__(self, pool, gateway, log):
        self.pool = pool
        self.gateway = gateway
        self.log = log

    def pay(self, request_id, customer, amount, coupon, today):
        """Returns the HTTP status for the request."""
        try:
            percent = discount(coupon, today)
        except CouponExpired:
            self.log(f"{request_id} coupon {coupon} expired")
            return 422
        connection = self.pool.acquire()
        try:
            self.gateway.charge(customer, amount * (100 - percent) / 100)
        except TimeoutError:
            self.log(f"{request_id} gateway timeout")
            return 504
        finally:
            self.pool.release(connection)
        return 200
